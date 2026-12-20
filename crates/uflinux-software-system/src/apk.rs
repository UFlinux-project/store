//! apk, run as a child process with its own words streamed out.
//!
//! Never a shell. The names come from a catalogue fetched over the network, and
//! `sh -c` would make a package called `x; reboot` into a command; and never `--`
//! either, because apk's own argument parser is not the portable one and a name
//! starting with a dash is then an option nobody asked for. Both are handled before
//! the fork, in [`crate::request`], so what is left here is the argv and the output.
//!
//! The output is the point. An install that takes four minutes has to say what it is
//! doing every time it does something, and an install that fails has to fail with
//! apk's sentence rather than an exit code, because the page cannot explain a
//! dependency problem it has not been told about.

use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::channel;
use std::thread::spawn;
use std::time::Duration;
use std::time::Instant;

use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::paths;

use crate::bus::Reporter;
use crate::progress;

/// apk's own budget for one transaction.
///
/// A whole-system upgrade on a mirror across an ocean is the case this has to
/// survive, and stopping it early costs a machine a half-written package database.
/// The store's bus budget has to be larger than this, or the page reports a timeout
/// instead of the reason apk gave.
const TRANSACTION_TIMEOUT: Duration = Duration::from_mins(30);

/// How often to look at a transaction that has printed nothing.
const POLL: Duration = Duration::from_millis(100);

/// Where apk is. Alpine has always put it in `/sbin`, and a service activated by the
/// bus daemon does not inherit a login shell's path, so the name is resolved rather
/// than trusted to `PATH`.
pub fn executable() -> Option<PathBuf> {
    ["/sbin/apk", "/bin/apk", "/usr/bin/apk"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

/// What apk may be asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    /// `apk add`, for an install.
    Add,
    /// `apk del`, for a removal.
    Remove,
    /// `apk fix <names>`, to bring the named packages to the newest indexed version.
    Fix,
    /// `apk upgrade`, keeping installed packages that the indexes do not list.
    Upgrade,
    /// `apk update`, to refresh the indexes apk itself reads. The store's own
    /// catalogue is fetched by the refresh helper; apk's copy is a different file and
    /// apk is the only thing that may write it.
    UpdateIndexes,
}

impl Verb {
    fn word(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "del",
            Self::Fix => "fix",
            Self::Upgrade => "upgrade",
            Self::UpdateIndexes => "update",
        }
    }

    fn names_packages(self) -> bool {
        matches!(self, Self::Add | Self::Remove | Self::Fix)
    }
}

/// The arguments, in order, for one verb.
pub fn arguments(verb: Verb, packages: &[String]) -> Vec<String> {
    arguments_from(verb, packages, &paths::etc_root())
}

/// The same, given the `/etc` apk is to be told about, so the argv can be read
/// without a root, a package database or an environment.
fn arguments_from(verb: Verb, packages: &[String], etc: &Path) -> Vec<String> {
    let mut arguments = global_options(etc);
    arguments.push(verb.word().to_string());
    if verb.names_packages() {
        arguments.extend(packages.iter().cloned());
    }
    arguments
}

/// The options that go before the verb.
fn global_options(etc: &Path) -> Vec<String> {
    let mut options = vec![
        // `--no-progress` keeps the output to one line per step, which is what
        // [`crate::progress`] reads; the bar apk would draw is control characters.
        String::from("--no-progress"),
        // `--quiet` still prints the steps and the errors, which is all the store
        // shows, and drops the per-file noise nobody reads.
        String::from("--quiet"),
    ];
    if let Some(root) = os_root(etc) {
        options.push(String::from("--root"));
        options.push(root);
    }
    options
}

/// The root apk should treat as `/`, when the store is pointed at a fixture tree.
///
/// This one is worth the function: a development tree sets the `/etc` override so
/// the repository page reads a fixture, and without the same move here apk would
/// install against the host's real repository list while the page showed the
/// fixture's. One disagreement between the two, and the wrong packages look installed.
fn os_root(etc: &Path) -> Option<String> {
    if etc == Path::new("/etc") {
        return None;
    }
    Some(etc.parent()?.display().to_string())
}

/// Runs one verb, forwarding every line of its output as a `Progress` signal.
pub fn run(verb: Verb, packages: &[String], report: &Reporter) -> Result<()> {
    run_arguments(verb, arguments(verb, packages), report)
}

pub fn install_official(packages: &[String], report: &Reporter) -> Result<()> {
    use ufstore_apk::repositories;

    if packages.iter().any(|name| {
        name.ends_with(".apk")
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
    }) {
        return Err(Error::unsupported(ufstore_core::mark(
            "An official APK install requires plain package names.",
        )));
    }
    let active = repositories::Repositories::load();
    let shipped = repositories::official_lines();
    let lines: Vec<_> = shipped
        .iter()
        .filter(|line| {
            let Some(url) = repositories::official_url(line) else {
                return false;
            };
            active.enabled().any(|entry| {
                entry.tag.is_none()
                    && repositories::official_url(&entry.url).is_some_and(|active| {
                        active.trim_end_matches('/') == url.trim_end_matches('/')
                    })
            })
        })
        .collect();
    if lines.is_empty() {
        return Err(Error::unsupported(ufstore_core::mark(
            "No official APK repositories are enabled.",
        )));
    }
    let list = tempfile::NamedTempFile::new().map_err(|error| {
        Error::io(
            ufstore_core::mark("creating official APK repository list"),
            error,
        )
    })?;
    let body = lines
        .iter()
        .map(|line| line.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(list.path(), body).map_err(|error| {
        Error::io(
            ufstore_core::mark("writing official APK repository list"),
            error,
        )
    })?;
    let mut args = global_options(&paths::etc_root());
    // An explicit repositories file replaces both the normal file and its drop-ins.
    args.extend([
        "--cache=no".into(),
        "--repositories-file".into(),
        list.path().display().to_string(),
        "add".into(),
    ]);
    args.extend(packages.iter().cloned());
    run_arguments(Verb::Add, args, report)
}

pub fn install_file(path: &Path, unverified: bool, report: &Reporter) -> Result<()> {
    let mut args = global_options(&paths::etc_root());
    if unverified {
        args.extend(
            [
                "--allow-untrusted",
                "--network=no",
                "--cache=no",
                "--repositories-file",
                "/dev/null",
            ]
            .map(str::to_string),
        );
    }
    args.extend(["add".to_string(), path.display().to_string()]);
    run_arguments(Verb::Add, args, report)
}

fn run_arguments(verb: Verb, arguments: Vec<String>, report: &Reporter) -> Result<()> {
    let Some(program) = executable() else {
        return Err(Error::unsupported(ufstore_core::mark(
            "apk is not on this system, so nothing can be installed or removed.",
        )));
    };
    let mut command = Command::new(program);
    command
        .args(arguments)
        // The sentences this module reads back are matched literally, so they have to
        // be the ones this file was written against.
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| Error::io(ufstore_core::mark("starting apk"), error))?;

    // Both pipes into one queue, on threads that exist only for this job: apk writes
    // its steps to standard output and its failures to standard error, and reading one
    // before the other would deadlock the moment either fills.
    let (sender, receiver) = channel::<String>();
    let mut pipes: Vec<Box<dyn Read + Send>> = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        pipes.push(Box::new(stdout));
    }
    if let Some(stderr) = child.stderr.take() {
        pipes.push(Box::new(stderr));
    }
    for pipe in pipes {
        let sender = sender.clone();
        spawn(move || {
            let mut lines = BufReader::new(pipe).lines();
            // Stops at a read error as well as at the end of input: either way apk is
            // finished with this pipe, and its exit status is the thing to believe now.
            while let Some(Ok(line)) = lines.next() {
                if sender.send(line).is_err() {
                    break; // the job gave up; nobody is reading any more
                }
            }
        });
    }
    drop(sender);

    let began = Instant::now();
    let mut failures: Vec<String> = Vec::new();
    loop {
        match receiver.recv_timeout(POLL) {
            Ok(line) => {
                if let Some(event) = progress::apk(&line) {
                    report.step(&event);
                }
                if line.trim_start().starts_with("ERROR:") {
                    failures.push(line);
                }
            }
            // Both readers have hit end of file, so apk has finished or died.
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) if began.elapsed() > TRANSACTION_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::unsupported(ufstore_core::mark(
                    "apk was still going after half an hour and was stopped. Run it by hand to see what it is waiting for.",
                )));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    let status = child
        .wait()
        .map_err(|error| Error::io(ufstore_core::mark("waiting for apk"), error))?;
    if status.success() {
        return Ok(());
    }
    // The first `ERROR:` line is apk's own summary; the lines under it have already
    // gone out as `detail` steps, so repeating them in the reply would only give the
    // page two places to read the same thing.
    let reason = failures
        .first()
        .map(|line| {
            line.trim_start()
                .trim_start_matches("ERROR:")
                .trim()
                .to_string()
        })
        .filter(|line| !line.is_empty())
        .unwrap_or_else(|| match status.code() {
            Some(code) => format!("apk {} stopped with code {code}", verb.word()),
            None => format!("apk {} was killed by a signal", verb.word()),
        });
    Err(Error::io(
        ufstore_core::mark("apk"),
        std::io::Error::other(reason),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(verb: Verb, packages: &[&str], etc: &Path) -> Vec<String> {
        let packages: Vec<String> = packages.iter().map(|name| (*name).to_string()).collect();
        arguments_from(verb, &packages, etc)
    }

    fn as_text(arguments: &[String]) -> Vec<&str> {
        arguments.iter().map(String::as_str).collect()
    }

    /// The argv, in order, for the verbs a page can ask for. Read as text because a
    /// dropped option is invisible in a `Vec<String>` comparison.
    #[test]
    fn an_install_asks_apk_for_the_named_packages_and_nothing_else() {
        // `arguments` reads the environment, and another test points that at a fixture.
        let _serial = crate::fixture_lock();
        assert_eq!(
            as_text(&words(Verb::Add, &["vim", "neovim"], Path::new("/etc"))),
            // `--no-progress` keeps the output to one line per step, and `--quiet`
            // keeps the steps and the errors and drops the per-file noise.
            vec!["--no-progress", "--quiet", "add", "vim", "neovim"]
        );
        assert_eq!(
            as_text(&words(Verb::Remove, &["vim"], Path::new("/etc"))),
            vec!["--no-progress", "--quiet", "del", "vim"]
        );
        // A refresh of the indexes has nothing installed to name or to drop.
        assert_eq!(
            as_text(&words(Verb::UpdateIndexes, &[], Path::new("/etc"))),
            vec!["--no-progress", "--quiet", "update"]
        );
        // The real `/etc` is apk's own default and costs an argument it does not need.
        assert!(
            !words(Verb::Add, &["vim"], Path::new("/etc"))
                .iter()
                .any(|a| a == "--root")
        );

        // A development tree that points the store's `/etc` at a fixture has to point
        // apk at the same tree, or the page shows one repository list while apk installs
        // against another.
        let fixture = crate::scratch("apk-argv");
        let rooted = words(Verb::Add, &["vim"], &fixture.join("etc"));
        let root = rooted
            .iter()
            .position(|argument| argument == "--root")
            .expect("the fixture root is passed on");
        assert_eq!(
            rooted[root + 1],
            fixture.display().to_string(),
            "apk is told the root, not the etc directory inside it"
        );

        // And what the page gets is what `run` will hand apk, not just what a fixture
        // of the option builder produces.
        let arguments = arguments(Verb::Add, &["vim".to_string()]);
        assert_eq!(as_text(&arguments).first().copied(), Some("--no-progress"));
        assert_eq!(arguments.last().expect("the package"), "vim");
    }

    #[test]
    fn whole_system_upgrade_keeps_packages_absent_from_repositories() {
        let everything = words(Verb::Upgrade, &[], Path::new("/etc"));
        assert_eq!(
            as_text(&everything),
            vec!["--no-progress", "--quiet", "upgrade"]
        );
        assert_eq!(
            as_text(&words(Verb::Fix, &["vim"], Path::new("/etc"))),
            vec!["--no-progress", "--quiet", "fix", "vim"]
        );
    }
}
