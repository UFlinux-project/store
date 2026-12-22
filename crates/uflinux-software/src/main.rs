//! The app store's entry point, which is one decision and one call.
//!
//! The decision is whether the arguments ask for a window at all: `--help` and `--version` are
//! answers in themselves, and an argument this store does not have is one sentence on standard
//! error. Printing either from inside the application would mean a window that opens, says nothing,
//! and has to be closed. [`cli`] does the reading; what is left of the command line after that is a
//! page to open, and opening a page needs the main loop.
//!
//! Everything else needs that loop too: the catalogue is read on a worker thread whose answers are
//! delivered to widgets on the main one, and every transaction is a call that returns later. There
//! is therefore no headless mode here to argue about — the binary that runs without a display is
//! `uflinux-software-refresh`, which is also the one the store runs when Refresh is pressed.
//!
//! The window, the pages and the state behind them are in [`ui`].

mod appimage;
mod cli;
mod regional;
mod ui;

use std::process::ExitCode;

fn main() -> ExitCode {
    ufstore_catalog::regional::install(regional::render);
    gettextrs::setlocale(gettextrs::LocaleCategory::LcAll, "");
    let _ = gettextrs::bindtextdomain(
        "uflinux-software",
        option_env!("LOCALEDIR").unwrap_or("/usr/share/locale"),
    );
    let _ = gettextrs::bind_textdomain_codeset("uflinux-software", "UTF-8");

    let mut arguments = std::env::args_os();
    let program = arguments.next().map_or_else(
        || String::from("uflinux-software"),
        |name| name.to_string_lossy().into_owned(),
    );
    let arguments: Vec<_> = arguments
        .map(|argument| match argument.into_string() {
            Ok(text) => text,
            Err(path) => {
                use gio::prelude::FileExt;
                gio::File::for_path(path).uri().to_string()
            }
        })
        .collect();
    match cli::parse(&arguments) {
        cli::Invocation::Help => {
            print!("{}", tr(cli::USAGE));
            ExitCode::SUCCESS
        }
        cli::Invocation::Version => {
            println!("{}", cli::version());
            ExitCode::SUCCESS
        }
        cli::Invocation::Reject(problem) => {
            eprintln!("uflinux-software: {problem}");
            ExitCode::FAILURE
        }
        cli::Invocation::RunAppImage(id) => match appimage::run(&id) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let message = error.message_in(tr);
                eprintln!("uflinux-software: {message}");
                ui::show_appimage_error(&message);
                ExitCode::FAILURE
            }
        },
        invocation => ui::run(invocation.uris(&program)),
    }
}

fn tr(message: &str) -> String {
    if message.is_empty() {
        return String::new();
    }
    gettextrs::dgettext("uflinux-software", message)
}
