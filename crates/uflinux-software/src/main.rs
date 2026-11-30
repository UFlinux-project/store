//! The app store's entry point, which is one line.
//!
//! Everything the store does needs the main loop: the catalogue is read on a worker thread whose
//! answers are delivered to widgets on the main one, and every transaction is a call that returns
//! later. There is therefore no headless mode here to argue about — the binary that runs without a
//! display is `uflinux-software-refresh`, which is also the one the store runs when Refresh is
//! pressed.
//!
//! The window, the pages and the state behind them are in [`ui`].

mod ui;

fn main() -> std::process::ExitCode {
    ui::run()
}
