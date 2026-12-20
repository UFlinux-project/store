//! What a running job says about itself, one step at a time.
//!
//! Both package tools already describe what they are doing in words: apk prints
//! `(2/7) Installing vim-9.2-r0` and libflatpak emits an `added` signal per ref. The
//! store's job row and its progress bar are driven by those words rather than by a
//! second protocol invented here, because a protocol the tool does not know about
//! goes wrong quietly - the bar fills while the download has stopped.
//!
//! So this module only translates, and throws away nothing: a line of apk's output
//! it does not recognise is still forwarded, as `output`, so the page can show what
//! the tool said instead of guessing from a spinner. The one exception is a blank
//! line, which would be an empty row.

use serde::Serialize;
use ufstore_flatpak::transaction::Progress as Step;

/// The payload of one `Progress` signal.
///
/// `package` and `percent` are absent rather than zero when the tool did not say: a
/// bar that jumps to 0% reads as a job that started over, and a name of `""` reads
/// as a package called nothing.
#[derive(Clone, Debug, Serialize)]
pub struct Progress {
    pub stage: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_bytes: Option<u64>,
}

impl Progress {
    fn new(stage: &'static str) -> Self {
        Self {
            stage,
            package: None,
            percent: None,
            message: None,
            download_bytes: None,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            // Only a stage name that is not a string could fail here. The page needs
            // to hear that the job is still moving, even if it cannot hear what from.
            "{\"stage\":\"output\"}".to_string()
        })
    }
}

/// One line of apk's output, with `--no-progress`, as a step.
///
/// Returns `None` only for a blank line. Everything else becomes a signal, because a
/// line the store has never seen is exactly the line a person needs to read when an
/// install goes wrong.
pub fn apk(line: &str) -> Option<Progress> {
    let text = line.trim_end_matches('\r');
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    // `(2/7) Installing vim-9.2-r0 [entire repo]`: the only lines that carry a
    // fraction, and the only reason the page has a bar at all.
    if let Some(step) = step_line(trimmed) {
        return Some(step);
    }
    // apk indents the detail of a failure under the `ERROR:` line that summarises it.
    if line.starts_with(' ') || line.starts_with('\t') {
        return Some(with_message("detail", trimmed));
    }
    if let Some(rest) = trimmed.strip_prefix("ERROR:") {
        return Some(with_message("failed", rest.trim_start()));
    }
    if let Some(rest) = trimmed.strip_prefix("WARNING:") {
        return Some(with_message("warning", rest.trim_start()));
    }
    if let Some(rest) = trimmed.strip_prefix("OK:") {
        let mut event = with_message("done", rest.trim_start());
        event.percent = Some(100);
        return Some(event);
    }
    if let Some(url) = trimmed.strip_prefix("fetch ") {
        return Some(with_message("fetching", url.trim_start()));
    }
    // `Executing busybox-1.37-r0.trigger`: the package being configured, which is the
    // part of an install that looks hung and usually is not. The script is named after
    // the package that shipped it, and a version is full of dots, so the name is
    // everything before the last one rather than everything before the first.
    if let Some(rest) = trimmed.strip_prefix("Executing ") {
        let script = rest.split_whitespace().next().unwrap_or(rest);
        let name = match script.rsplit_once('.') {
            Some((name, "trigger" | "hook" | "pre-upgrade" | "post-upgrade"))
                if !name.is_empty() =>
            {
                name
            }
            _ => script,
        };
        let mut event = Progress::new("configuring");
        event.package = Some(name.to_string());
        return Some(event);
    }
    Some(with_message("output", trimmed))
}

fn with_message(stage: &'static str, message: &str) -> Progress {
    let mut event = Progress::new(stage);
    event.message = Some(message.to_string());
    event
}

/// The `(done/total) Verb package` line, and the fraction inside it.
fn step_line(trimmed: &str) -> Option<Progress> {
    let (counts, rest) = trimmed.strip_prefix('(')?.split_once(')')?;
    let (done, total) = counts.split_once('/')?;
    let done = done.parse::<u32>().ok()?;
    let total = total.parse::<u32>().ok()?;
    if total == 0 || done > total {
        return None;
    }
    let (verb, argument) = match rest.trim().split_once(char::is_whitespace) {
        Some((verb, argument)) => (verb, argument.trim()),
        None => (rest.trim(), ""),
    };
    let stage = match verb {
        "Installing" => "installing",
        "Upgrading" => "updating",
        "Purging" | "Deleting" => "removing",
        // An apk verb this build has never printed is still a step with a fraction,
        // so the bar keeps moving and the page simply has no name to show.
        _ => "working",
    };
    // Only the first word is the package: apk puts the previous version, a size or a
    // repository name after it, and none of those belong in a job row.
    let mut event = Progress::new(stage);
    event.package = argument
        .split_whitespace()
        .next()
        .filter(|name| !name.starts_with('('))
        .map(str::to_string);
    event.percent = Some(((done * 100 / total).min(100)) as u8);
    Some(event)
}

/// One libflatpak signal, as a step.
///
/// There is no percentage for a queued or finished ref: libflatpak says when a step
/// was added and when it ended but never how many it is going to add, and a total the
/// store invented from the first step would be wrong for every install that pulls a
/// runtime. The page counts the two signals against each other instead, which is the
/// only number that is true.
pub fn flatpak(step: &Step) -> Progress {
    match step {
        Step::Estimate { bytes } => {
            let mut event = Progress::new("resolved");
            event.download_bytes = Some(*bytes);
            event
        }
        Step::Queued { what } => named("queued", what),
        Step::Done { what } => named("finished", what),
        Step::Operation { what, fraction } => {
            let mut event = named("receiving", what);
            event.percent = if fraction.is_finite() {
                Some(((fraction.clamp(0., 1.) * 100.).round()) as u8)
            } else {
                None
            };
            event
        }
    }
}

fn named(stage: &'static str, package: &str) -> Progress {
    let mut event = Progress::new(stage);
    event.package = Some(package.to_string());
    event
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn parsed(line: &str) -> Value {
        serde_json::from_str(&apk(line).expect("every line is a step").to_json()).expect("JSON")
    }

    /// The only lines that carry a fraction, and therefore the only reason the page
    /// has a bar.
    #[test]
    fn an_apk_step_line_becomes_a_step_with_a_percentage() {
        let first = parsed("(1/1) Installing vim-9.2-r0 [entire repo]");
        assert_eq!(first["stage"], "installing");
        assert_eq!(first["package"], "vim-9.2-r0");
        assert_eq!(first["percent"], 100);

        let middle = parsed("(3/12) Upgrading linux-lts-6.12-r1 (6.6-r0 -> 6.12-r1)");
        assert_eq!(middle["stage"], "updating");
        assert_eq!(middle["package"], "linux-lts-6.12-r1");
        assert_eq!(middle["percent"], 25);
        assert_eq!(parsed("(1/1) Purging vim-9.2-r0")["stage"], "removing");

        // A fraction that is not one must not become a bar of zero: the page would
        // read it as a job that started over.
        assert!(step_line("(9/4) Installing vim-1-r0").is_none());
        assert!(step_line("(1/0) Installing vim-1-r0").is_none());
        assert_eq!(parsed("(x/y) Installing vim-1-r0")["stage"], "output");
    }

    /// Everything else apk prints, kept: a line the store has never seen is exactly
    /// the line a person needs when an install goes wrong.
    #[test]
    fn what_apk_says_about_itself_reaches_the_page_unchanged() {
        let summary = parsed("OK: 25 MiB in 300 packages");
        assert_eq!(summary["stage"], "done");
        assert_eq!(summary["percent"], 100);
        assert_eq!(summary["message"], "25 MiB in 300 packages");
        assert!(
            summary.get("package").is_none(),
            "the summary names no package"
        );

        let failure = parsed("ERROR: unable to select packages:");
        assert_eq!(failure["stage"], "failed");
        assert_eq!(failure["message"], "unable to select packages:");
        // A bar that moved would claim progress was made, so no percentage.
        assert!(failure.get("percent").is_none());
        // apk indents the detail of a failure under the line that summarises it.
        let detail = parsed("  requested virtual: vim=9.9-r9 (no such package/version)");
        assert_eq!(detail["stage"], "detail");
        assert!(
            detail["message"]
                .as_str()
                .expect("the detail")
                .starts_with("requested virtual:")
        );
        assert_eq!(
            parsed("WARNING: (missing:1) libssl3 so.57")["stage"],
            "warning"
        );
        assert_eq!(
            parsed("fetch https://dl-cdn.alpinelinux.org/alpine/v3.25/main/x86_64/APKINDEX.tar.gz")
                ["stage"],
            "fetching"
        );
        // The package being configured, which is the part of an install that looks hung
        // and usually is not. The script is named after the package, dots and all.
        let trigger = parsed("Executing kernel-hooks-6.12-r0.trigger");
        assert_eq!(trigger["stage"], "configuring");
        assert_eq!(trigger["package"], "kernel-hooks-6.12-r0");
        assert_eq!(
            parsed("Executing busybox-1.37.5-r0.trigger")["package"],
            "busybox-1.37.5-r0"
        );
        assert_eq!(
            parsed("some future line nobody has parsed")["stage"],
            "output"
        );
        // A blank line would be an empty row.
        assert!(apk("").is_none());
        assert!(apk("   \r\n").is_none());
    }

    #[test]
    fn a_flatpak_step_reports_only_what_libflatpak_actually_knows() {
        let queued: Value = serde_json::from_str(
            &flatpak(&Step::Queued {
                what: "app/org.gnome.Calculator/x86_64/stable".to_string(),
            })
            .to_json(),
        )
        .expect("JSON");
        assert_eq!(queued["stage"], "queued");
        assert_eq!(
            queued["package"],
            Value::from("app/org.gnome.Calculator/x86_64/stable")
        );
        assert!(queued.get("percent").is_none(), "libflatpak gives no total");
        assert!(matches!(
            flatpak(&Step::Done {
                what: "app/a.b/x86_64/stable".to_string()
            })
            .stage,
            "finished"
        ));

        let downloading: Value = serde_json::from_str(
            &flatpak(&Step::Operation {
                what: "app/org.gnome.Calculator/x86_64/stable".to_string(),
                fraction: 0.25,
            })
            .to_json(),
        )
        .expect("JSON");
        assert_eq!(downloading["stage"], "receiving");
        assert_eq!(downloading["percent"], 25);

        // A libflatpak progress of not-a-number is not a percentage, and a bar at zero
        // would read as a download that stopped.
        let nonsense: Value = serde_json::from_str(
            &flatpak(&Step::Operation {
                what: "runtime/org.gnome.Platform/x86_64/49".to_string(),
                fraction: f64::NAN,
            })
            .to_json(),
        )
        .expect("JSON");
        assert!(nonsense.get("percent").is_none());
    }
}
