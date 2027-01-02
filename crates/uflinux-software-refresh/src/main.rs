//! `uflinux-software-refresh` - the program that keeps the store's catalogue current.
//!
//! It is a separate binary rather than a thread in the interface for three reasons: it has
//! to run at login, before any window exists, so that the badge on the icon is honest; it
//! has to keep running when the store is closed, on a machine with 512 MiB of memory where
//! a second copy of the interface's heap would be the largest thing in RAM; and it has to
//! be killable without taking a window down with it.
//!
//! It is not setuid, not polkit-authorized and not root: it reads `/etc/apk/repositories`,
//! downloads a few megabytes and writes only inside `$XDG_CACHE_HOME/uflinux/software`, all
//! of which an ordinary user may do. Installing is a different program.
//!
//! ```text
//! uflinux-software refresh             fetch what changed, rebuild both caches, print a summary
//! uflinux-software refresh --offline   rebuild from what is already downloaded
//! uflinux-software refresh --json      the same work, one JSON object on stdout
//! uflinux-software refresh --status    what the last refresh did, contacting nothing
//! ```
//!
//! The exit code is 0 when every source answered and 1 when any of them did not, because
//! the systemd user unit that runs this at login should log a failure without the store
//! having to be open. Nothing is ever written that would make the store show less than it
//! did before: both caches are replaced at the end, together, or not at all.

use std::collections::{BTreeSet, HashSet};
use std::io::Write;
use std::panic::catch_unwind;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::channel;
use std::thread;

use ufstore_apk::installed::Installed;
use ufstore_apk::metainfo::ComponentMeta;
use ufstore_apk::metainfo::DesktopEntry;
use ufstore_apk::repositories::Repositories;
use ufstore_catalog::Aliases;
use ufstore_catalog::FlatpakOffer;
use ufstore_catalog::MetaIndex;
use ufstore_core::Cancel;
use ufstore_core::Preferences;
use ufstore_core::Source;
use ufstore_core::SourceKind;
use ufstore_core::paths;
use ufstore_http::Fetch;
use ufstore_index::CacheLayout;
use ufstore_index::Change;
use ufstore_index::Event;
use ufstore_index::Refresh;
use ufstore_index::Report;

/// What the command line asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Arguments {
    command: Command,
    offline: bool,
    /// Skip the flatpak half entirely: what `--no-flatpak` is for is a machine where
    /// flatpak is not installed and the store is being debugged, and a developer's chroot.
    no_flatpak: bool,
    arch: Option<String>,
    cache: Option<std::path::PathBuf>,
    /// Login passes --login. The optional timer uses --unattended.
    /// Both honor the Store preference. Only login skips a recent refresh.
    login: bool,
    unattended: bool,
    /// `--json`: the format of the summary, which is a separate choice from the command,
    /// so `status --json` asks about the last run and prints it keyed.
    json: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Command {
    #[default]
    Refresh,
    Status,
}

impl Arguments {
    fn parse(argv: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut args = Arguments::default();
        for argument in argv {
            match argument.as_str() {
                "refresh" => args.command = Command::Refresh,
                "status" | "--status" => args.command = Command::Status,
                "--offline" => args.offline = true,
                "--no-flatpak" => args.no_flatpak = true,
                "--unattended" => args.unattended = true,
                "--login" => {
                    args.login = true;
                    args.unattended = true;
                }
                "--json" => args.json = true,
                other if other.starts_with("--arch=") => {
                    args.arch = Some(other["--arch=".len()..].to_string());
                }
                other if other.starts_with("--cache=") => {
                    args.cache = Some(std::path::PathBuf::from(&other["--cache=".len()..]));
                }
                other if other.starts_with("--") => {
                    return Err(format!("unknown option {other}"));
                }
                other => return Err(format!("unknown command {other}")),
            }
        }
        Ok(args)
    }
}

/// Whether a run that nobody asked for goes ahead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Permission {
    /// The person allows background checking.
    Allowed,
    /// The person switched it off, and the run is over before it reached the network.
    Refused,
    /// The preference file could not be read, so the defaults - which allow it - decide, and
    /// the run says so rather than looking like a decision that was made on purpose. A file
    /// that cannot be read can only mean `Allowed` or this: a switch that was read as off
    /// came out of the file, and a file that came out of the file was read.
    Guessed,
}

/// The decision, as a function of the preferences rather than of the command line, because
/// this is the one place in this program where a file on disk can stop a download and that
/// is worth being able to check without a cache directory, a mirror, or a home directory.
fn permission(preferences: &Preferences, unreadable: bool) -> Permission {
    match (preferences.check_at_login, unreadable) {
        (false, _) => Permission::Refused,
        (true, true) => Permission::Guessed,
        (true, false) => Permission::Allowed,
    }
}

// Only the one-shot worker changes its own placement. Respect foreign
// hierarchies and keep working on systems without delegated CPU control.
fn background_priority() {
    use std::{fs, path::Path};
    let placed = fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|groups| {
            let path = groups.lines().find_map(|line| line.strip_prefix("0::/"))?;
            // SAFETY: getuid has no preconditions.
            let uid = unsafe { libc::getuid() };
            let prefix = format!("uflinux-{uid}-");
            let (parent, rest) = match path.split_once('/')? {
                (id, rest)
                    if id
                        .strip_prefix('c')
                        .is_some_and(|n| n.parse::<u64>().is_ok()) =>
                {
                    (id, rest)
                }
                _ => ("", path),
            };
            let (session, _) = rest.split_once('/')?;
            session.strip_prefix(&prefix)?.parse::<u32>().ok()?;
            let dir = Path::new("/sys/fs/cgroup")
                .join(parent)
                .join(session)
                .join("background");
            fs::write(dir.join("cgroup.procs"), "0").ok()?;
            dir.join("cpu.weight").exists().then_some(())
        });
    // SAFETY: scalar arguments only. Best-effort I/O class, priority 6.
    unsafe {
        if placed.is_none() {
            libc::nice(5);
        }
        libc::syscall(libc::SYS_ioprio_set, 1, 0, (2 << 13) | 6);
    }
}

mod resolve;
fn main() -> ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("resolve")) {
        return resolve::run(std::env::args().skip(2).collect());
    }
    gettextrs::setlocale(gettextrs::LocaleCategory::LcAll, "");
    let _ = gettextrs::bindtextdomain(
        "uflinux-software",
        option_env!("LOCALEDIR").unwrap_or("/usr/share/locale"),
    );
    let _ = gettextrs::bind_textdomain_codeset("uflinux-software", "UTF-8");

    let args = match Arguments::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("uflinux-software-refresh: {message}");
            eprintln!(
                "usage: uflinux-software-refresh [refresh|status] [--offline] [--no-flatpak] \
                 [--unattended | --login] [--arch=NAME] [--cache=DIR]"
            );
            return ExitCode::FAILURE;
        }
    };

    if args.command == Command::Refresh && args.unattended {
        background_priority();
    }
    match run(&args) {
        Ok(problems) => {
            if problems {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(message) => {
            eprintln!("uflinux-software-refresh: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Does the work. Returns whether anything was wrong, which is what the exit code says.
fn run(args: &Arguments) -> Result<bool, String> {
    let cache = CacheLayout::new(&args.cache.clone().unwrap_or_else(paths::cache_dir));
    match args.command {
        Command::Status => {
            print_status(&cache, args.json);
            Ok(false)
        }
        Command::Refresh => {
            if args.unattended && paths::live_session() {
                return Ok(false);
            }
            let (preferences, unreadable) = Preferences::load();
            let preferences_valid = unreadable.is_none();
            if args.unattended {
                match permission(&preferences, unreadable.is_some()) {
                    // The switch on the store's preferences page is a person saying that this
                    // machine need not phone home when they did not ask it to.
                    Permission::Refused => {
                        println!(
                            "not refreshing: checking for updates in the background is \
                             switched off in the store's preferences"
                        );
                        return Ok(false);
                    }
                    // A preference file that cannot be read is not permission to ignore that
                    // switch: the defaults say to check, so an unreadable file refreshes and
                    // says why it is doing so.
                    Permission::Guessed => eprintln!(
                        "uflinux-software-refresh: {} could not be read ({reason}); refreshing \
                         anyway, because that is what the defaults say",
                        Preferences::path().display(),
                        reason = unreadable
                            .map(|error| error.to_string())
                            .unwrap_or_default(),
                    ),
                    Permission::Allowed => {}
                }
            }
            cache.ensure().map_err(|error| error.message())?;
            let lock = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(cache.root().join("refresh.lock"))
                .map_err(|error| format!("Could not open refresh lock: {error}"))?;
            let login = args.login && !args.offline;
            let marker = cache.root().join("login-refresh-success.json");
            if login {
                match lock.try_lock() {
                    Ok(()) => {}
                    Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
                    Err(error) => return Err(format!("Could not lock the refresh cache: {error}")),
                }
            } else {
                lock.lock()
                    .map_err(|error| format!("Could not lock the refresh cache: {error}"))?;
            }

            let sources = sources();
            if sources.is_empty() {
                eprintln!(
                    "uflinux-software-refresh: no apk repositories are configured in {}",
                    paths::apk_dir().join("repositories").display()
                );
            }
            let installed = Installed::load().ok();
            let meta = MetaIndex::build(&ComponentMeta::scan_all(), &DesktopEntry::scan_all());
            let aliases = published_aliases().unwrap_or_else(Aliases::builtin);

            let mut request = Refresh::new(&sources, &preferences, cache.clone())
                .with_metadata(meta)
                .with_aliases(aliases)
                .offline(args.offline)
                .with_fetch(Fetch::new());
            if let Some(installed) = &installed {
                request = request.with_installed(installed);
            }
            if let Some(arch) = &args.arch {
                request.arch.clone_from(arch);
            }

            let scope = (!args.offline && installed.is_some() && preferences_valid)
                .then(|| local_scope(args.no_flatpak))
                .flatten();
            let online = cache.root().join("online-refresh-v1.json");
            if login
                && let Some(scope) = scope.as_deref()
                && let Ok(check) = ufstore_core::atomic::read_json::<OnlineCheck>(&online)
                && check.recent()
                && let Some(report) = request.recent_generation(scope, &check.generation)
            {
                notify_once(
                    &cache,
                    &check.fresh,
                    &marker,
                    Some(&check.generation),
                    report.updates,
                )?;
                return Ok(false);
            }
            // Invalidate before any fetch. A crash or partial run cannot bless
            // an earlier check, even if the fetched bytes happen to match.
            if let Err(error) = std::fs::remove_file(&online)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                return Err(error.to_string());
            }
            // Run hub discovery alongside APK indexing, then join the offers before publishing.
            let flatpak = if args.no_flatpak {
                None
            } else {
                if args.json && std::env::var_os("UFLINUX_STORE_REPORT_PROGRESS").is_some() {
                    eprintln!(
                        "store-progress: {}",
                        ufstore_core::mark("Reading Flatpak sources")
                    );
                }
                Some(scan_installations(cache.root().to_path_buf(), args.offline))
            };
            let flatpak_report = if let Some((arrived, report)) = flatpak {
                request = request.with_flatpak_from(arrived);
                Some(report)
            } else {
                None
            };
            let mut rows = None;
            if under_pressure()
                && let Some(rx) = &flatpak_report
            {
                rows = rx.recv().ok();
            }
            let mut progress = printer(args.json);
            let mut report = request
                .refresh_scoped(&mut progress, &Cancel::new(), scope.as_deref(), || {
                    if args.no_flatpak {
                        return true;
                    }
                    if rows.is_none() {
                        rows = flatpak_report.and_then(|rx| rx.recv().ok());
                    }
                    rows.as_ref().is_some_and(|rows| {
                        rows.iter()
                            .all(|row| row.refs_current && row.issue.is_none())
                    })
                })
                .map_err(|error| error.message())?;
            if !args.no_flatpak && rows.is_none() {
                rows = Some(vec![ufstore_flatpak::installs::RemoteRefresh::failed(
                    "flatpak".into(),
                    "Flatpak worker unavailable".into(),
                )]);
            }
            std::fs::write(cache.root().join("catalog.locale"), paths::message_locale())
                .map_err(|error| error.to_string())?;
            let mut fresh = report
                .sources
                .iter()
                .filter(|source| matches!(source.change, Change::Updated | Change::Unchanged))
                .map(|source| source.key.clone())
                .collect::<std::collections::HashSet<_>>();
            if let Some(rows) = rows {
                fresh.extend(
                    rows.iter()
                        .filter(|row| row.refs_current)
                        .map(|row| row.key.clone()),
                );
                report
                    .sources
                    .extend(rows.into_iter().map(|row| ufstore_index::SourceReport {
                        key: row.key,
                        url: row.url,
                        change: if row.issue.is_some() {
                            ufstore_index::Change::Failed
                        } else if args.offline {
                            ufstore_index::Change::Cached
                        } else {
                            ufstore_index::Change::Updated
                        },
                        records: row.records,
                        bytes: 0,
                        message: row.issue,
                    }));
            }
            let json = Json::of(&report);
            ufstore_core::atomic::write_json(&cache.refresh_report_path(), &json)
                .map_err(|error| error.message())?;
            if !fresh.is_empty()
                && !report.has_problems()
                && scope.is_some()
                && report.sources.iter().all(|row| {
                    matches!(
                        row.change,
                        Change::Updated | Change::Unchanged | Change::Skipped
                    )
                })
                && let Some(generation) = request.published_generation()
            {
                let check = OnlineCheck {
                    generation,
                    fresh,
                    checked: ufstore_http::now_unix(),
                };
                ufstore_core::atomic::write_json(&online, &check).map_err(|e| e.message())?;
                if login {
                    notify_once(
                        &cache,
                        &check.fresh,
                        &marker,
                        Some(&check.generation),
                        report.updates,
                    )?;
                }
            } else if login && !fresh.is_empty() {
                notify_once(&cache, &fresh, &marker, None, report.updates)?;
            }
            if args.json {
                print!(
                    "{}",
                    serde_json::to_string(&json).map_err(|error| error.to_string())?
                );
            } else {
                print_summary(&report);
            }
            Ok(report.has_problems())
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct OnlineCheck {
    generation: String,
    fresh: std::collections::HashSet<String>,
    checked: i64,
}

impl OnlineCheck {
    fn recent(&self) -> bool {
        (0..6 * 3600).contains(&ufstore_http::now_unix().saturating_sub(self.checked))
    }
}

fn local_scope(disabled: bool) -> Option<String> {
    use ufstore_flatpak::installs::{installed_refs, open, remote_entries};
    if disabled {
        return Some("apk-only".into());
    }
    let mut scopes = Vec::new();
    for scope in [ufstore_core::Scope::System, ufstore_core::Scope::User] {
        let installation = open(scope).ok()?;
        scopes.push((
            scope,
            remote_entries(&installation, scope).ok()?,
            installed_refs(&installation, scope).ok()?,
        ));
    }
    ufstore_index::fingerprint(&scopes)
}

fn under_pressure() -> bool {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("MemAvailable:")?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
        })
        .is_some_and(|kb| kb < 160 * 1024)
}

// A catalogue generation can change without any new update. Remember the
// actual offers under the same refresh lock used to publish the catalogue.
#[derive(Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct Announced {
    generation: Option<String>,
    offers: BTreeSet<Update>,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Update {
    source: String,
    component: String,
    package: String,
    version: String,
}

impl Announced {
    fn reconcile(&mut self, fresh: &HashSet<String>, mut current: BTreeSet<Update>) -> bool {
        let added = !current.is_subset(&self.offers);
        // Missing or failed repositories cannot confirm that an update went away.
        self.offers.retain(|offer| !fresh.contains(&offer.source));
        self.offers.append(&mut current);
        added
    }
}

fn notify_once(
    cache: &CacheLayout,
    fresh: &HashSet<String>,
    marker: &std::path::Path,
    generation: Option<&str>,
    updates: usize,
) -> Result<(), String> {
    use ufstore_core::atomic::{read_json, write_json};
    let mut previous = read_json::<Announced>(marker).unwrap_or_default();
    if generation.is_some() && previous.generation.as_deref() == generation {
        return Ok(());
    }
    let mut offers = BTreeSet::new();
    let mut count = 0;
    if updates > 0 {
        let bytes = std::fs::read(cache.catalog_path()).map_err(|error| error.to_string())?;
        let catalogue = ufstore_catalog::read(&bytes).map_err(|error| error.message())?;
        for index in (0..catalogue.len()).filter(|&i| catalogue.has_update_at(i)) {
            let Some(entry) = catalogue.entry_at(index) else {
                continue;
            };
            let mut confirmed = false;
            for offer in entry.offerings.into_iter().filter(|o| o.is_update()) {
                let source = match offer.kind {
                    SourceKind::Apk => offer.source_key,
                    SourceKind::Flatpak => {
                        let scope = if offer.scope.unwrap_or_default() == ufstore_core::Scope::User
                        {
                            "user"
                        } else {
                            "system"
                        };
                        format!("{} ({scope})", offer.source_key)
                    }
                };
                if fresh.contains(&source) {
                    confirmed = true;
                    offers.insert(Update {
                        source,
                        component: entry.id.as_str().to_owned(),
                        package: offer.package,
                        version: offer.version,
                    });
                }
            }
            count += usize::from(confirmed);
        }
    }
    if previous.reconcile(fresh, offers)
        && let Err(error) = notify_updates(count)
    {
        eprintln!("uflinux-software-refresh: could not notify about updates: {error}");
        return Ok(());
    }
    previous.generation = generation.map(str::to_owned);
    write_json(marker, &previous).map_err(|e| e.message())
}

#[test]
fn announce_only_new_offers_across_partial_checks() {
    let offer = |source: &str, version: &str| Update {
        source: source.into(),
        component: "app".into(),
        package: "app".into(),
        version: version.into(),
    };
    let mut seen = Announced::default();
    let both = HashSet::from(["apk".into(), "flatpak".into()]);
    let all = || BTreeSet::from([offer("apk", "2"), offer("flatpak", "3")]);
    assert!(seen.reconcile(&both, all()));
    assert!(!seen.reconcile(&both, all()));
    assert!(!seen.reconcile(
        &HashSet::from(["apk".into()]),
        BTreeSet::from([offer("apk", "2")])
    ));
    assert!(!seen.reconcile(&both, all()));
    assert!(!seen.reconcile(&both, BTreeSet::from([offer("apk", "2")])));
    assert!(seen.reconcile(&both, BTreeSet::from([offer("apk", "3")])));
    assert!(!seen.reconcile(&both, BTreeSet::new()));
    assert!(seen.reconcile(&both, all()));
}

/// The body of the update notification, in the language the refresh runs in. The
/// catalogue picks the plural form and the number goes in afterwards, because a language
/// with three of them cannot be served by choosing an English sentence and pasting a
/// digit into it.
fn update_notice(updates: usize) -> String {
    if updates == 1 {
        tr(mark("1 update is available"))
    } else {
        trn(
            "{count} update is available",
            "{count} updates are available",
            updates,
        )
        .replace(
            "{count}",
            &ufstore_catalog::regional::number(updates as f64, 0),
        )
    }
}

/// The catalogue the software centre answers in is the one `tr` below looks up: the refresh
/// runs as the user, from a timer, with the user's locale, and its notification is the
/// centre's own news.
fn trn(one: &str, many: &str, count: usize) -> String {
    gettextrs::dngettext(
        "uflinux-software",
        one,
        many,
        u32::try_from(count).unwrap_or(u32::MAX),
    )
}

/// Flags a sentence this program translates when it builds the notification.
const fn mark(text: &str) -> &str {
    text
}

fn notify_updates(updates: usize) -> Result<(), gio::glib::Error> {
    use gio::prelude::*;

    let connection = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)?;
    let body = update_notice(updates);
    let hints =
        std::collections::HashMap::from([("desktop-entry", "org.uflinux.Software".to_variant())]);
    connection.call_sync(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        Some(
            &(
                "Store",
                0u32,
                "org.uflinux.Software",
                &tr(mark("Software updates")),
                body,
                Vec::<String>::new(),
                hints,
                -1i32,
            )
                .to_variant(),
        ),
        None,
        gio::DBusCallFlags::NONE,
        3000,
        None::<&gio::Cancellable>,
    )?;
    Ok(())
}

/// Discover Flatpak offers and report completeness independently. Both
/// channels are unbounded and each receives at most one message.
fn scan_installations(
    cache: PathBuf,
    offline: bool,
) -> (
    Receiver<Vec<FlatpakOffer>>,
    Receiver<Vec<ufstore_flatpak::installs::RemoteRefresh>>,
) {
    let (arrived, waiting) = channel();
    let (reported, reports) = channel();
    if let Err(why) = thread::Builder::new()
        .name("uf-refresh-flatpak".to_string())
        .spawn(move || {
            let (offers, rows) =
                catch_unwind(|| ufstore_flatpak::installs::collect_catalogue(&cache, offline))
                    .unwrap_or_else(|_| {
                        eprintln!(
                            "uflinux-software-refresh: the flatpak scan stopped unexpectedly; the \
                     catalogue will name no flatpak applications this time"
                        );
                        (
                            Vec::new(),
                            vec![ufstore_flatpak::installs::RemoteRefresh::failed(
                                "flatpak".into(),
                                "Flatpak scan failed".into(),
                            )],
                        )
                    });
            let _ = reported.send(rows);
            // A refresh that was cancelled has stopped listening; nothing is gained by saying so.
            let _ = arrived.send(offers);
        })
    {
        eprintln!(
            "uflinux-software-refresh: could not start the flatpak scan ({why}); the catalogue \
             will name no flatpak applications this time"
        );
    }
    (waiting, reports)
}

/// The apk sources, in the order apk itself would read them.
///
/// Every configured line is a source, switched off ones included: the repository page has
/// to be able to show a disabled repository and say why it shows nothing.
fn sources() -> Vec<Source> {
    Repositories::load()
        .lines()
        .iter()
        .enumerate()
        .map(|(position, line)| Source {
            key: line.key(),
            kind: SourceKind::Apk,
            title: title_of(line),
            url: Some(line.url.clone()),
            origin: line.origin,
            enabled: line.enabled,
            managed: line.managed,
            file: Some(line.file.display().to_string()),
            index: position as u16,
        })
        .collect()
}

/// The name the repository page shows: the repository's own name, which is the last path
/// element of its URL and the word a person uses for it.
fn title_of(line: &ufstore_apk::repositories::RepoLine) -> String {
    line.title()
}

/// The published package-to-component overlay, if the distro ships one.
///
/// It is data, not code, and it is in the `uflinux-software-data` package rather than
/// compiled in, so a wrong mapping is fixed by an update rather than by a rebuild. The
/// result already contains the compiled table, which `from_json` starts from; a file that
/// contradicts it wins, because the file is newer than this binary.
///
/// `UFLINUX_SOFTWARE_DATA_DIR` moves the root, so a build tree can be measured against
/// the `data/aliases.json` it will install instead of only against the compiled table.
fn published_aliases() -> Option<Aliases> {
    let path = ufstore_core::paths::aliases_path();
    let text = std::fs::read_to_string(&path).ok()?;
    match Aliases::from_json(&text) {
        Ok(aliases) => Some(aliases),
        Err(message) => {
            eprintln!(
                "uflinux-software-refresh: ignoring {}, and filing what it would have \
                 named by its package name: {message}",
                path.display()
            );
            None
        }
    }
}

/// The line-by-line progress sink: one line per step on a terminal, nothing for `--json`,
/// where the single object at the end is the whole story.
fn printer(json: bool) -> impl FnMut(Event) {
    let report_progress = std::env::var_os("UFLINUX_STORE_REPORT_PROGRESS").is_some();
    move |event| {
        if json {
            if report_progress {
                let step = match event {
                    Event::Checking { key } => format!("Checking {key}"),
                    Event::Parsed { key, .. } => format!("Reading {key}"),
                    Event::Catalog { .. } => ufstore_core::mark("Building the search index").into(),
                    Event::Indexed { .. } => {
                        ufstore_core::mark("Finishing catalogue refresh").into()
                    }
                    _ => return,
                };
                eprintln!("store-progress: {step}");
            }
            return;
        }
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        let _ = match event {
            Event::Checking { key } => writeln!(out, "checking {key}"),
            Event::Updated { key, bytes } => writeln!(out, "{key}: {bytes} bytes"),
            Event::Unchanged { key } => writeln!(out, "{key}: unchanged"),
            Event::Cached { key } => writeln!(out, "{key}: cached copy"),
            Event::Failed { key, message } => writeln!(out, "{key}: {message}"),
            Event::Parsed { key, records } => writeln!(out, "{key}: {records} packages"),
            Event::Catalog { entries, bytes } => {
                writeln!(out, "catalogue: {entries} entries, {bytes} bytes")
            }
            Event::Indexed { bytes } => writeln!(out, "search index: {bytes} bytes"),
        };
        let _ = out.flush();
    }
}

fn print_summary(report: &Report) {
    let problems = report.problems().len();
    println!(
        "{} entries: {} applications, {} system tools, {} components; \
         {} installed, {} with an update",
        report.entries,
        report.applications,
        report.utilities,
        report.components,
        report.installed,
        report.updates,
    );
    println!(
        "{} downloaded in {:.1}s, catalogue {} bytes, index {} bytes",
        report.downloaded_bytes,
        report.took.as_secs_f64(),
        report.catalog_bytes,
        report.index_bytes,
    );
    for source in report
        .sources
        .iter()
        .filter(|source| source.change.is_problem())
    {
        println!(
            "problem: {} ({}): {}",
            source.key,
            source.change.label(),
            source
                .message
                .clone()
                .unwrap_or_else(|| "no reason given".to_string())
        );
    }
    if problems == 0 {
        println!("{}", crate::tr("every repository answered"));
    }
}

/// What the last refresh did, from the files alone: no network, no locks, no side effects.
/// What the last run left behind, contacting nothing. With `--json` the same facts are one
/// object, for the store's repository page, which shows this rather than running a refresh
/// just to find out how old the catalogue is.
fn print_status(cache: &CacheLayout, json: bool) {
    // The facts are gathered first and shaped afterwards: the text and the JSON have to say
    // the same thing, and two functions that each read the catalogue would drift apart.
    let catalog = cache.catalog_path();
    let age_minutes = std::fs::metadata(&catalog)
        .and_then(|meta| meta.modified())
        .ok()
        .map(|modified| modified.elapsed().unwrap_or_default().as_secs() / 60);
    // The file stays alive while the view does: a catalogue view points into the bytes it
    // was read from.
    let bytes = std::fs::read(&catalog).ok();
    let problem = bytes
        .as_ref()
        .and_then(|bytes| ufstore_catalog::read(bytes).err());
    let missing = match (&bytes, &problem) {
        (None, _) => "not built yet",
        (Some(_), Some(_)) => "unreadable; the store will rebuild it",
        (Some(_), None) => "",
    };

    let state = ufstore_http::FetchState::load_from(&cache.state_path());
    let now = ufstore_http::now_unix();
    // The three facts per download, taken out of the state at once: both output shapes
    // below read this, and neither should have to reach back into the state.
    let checked: Vec<(&str, i64, u64)> = state
        .urls()
        .filter_map(|url| {
            state
                .get(url)
                .map(|record| (url, record.fetched_unix, record.bytes))
        })
        .collect();

    let Some(view) = bytes
        .as_ref()
        .and_then(|bytes| ufstore_catalog::read(bytes).ok())
    else {
        if json {
            println!("{}", serde_json::json!({ "catalogue": missing }));
        } else {
            println!("catalogue: {missing}");
        }
        return;
    };

    let stats = view.stats();
    let sources: Vec<String> = view
        .sources()
        .iter()
        .map(|source| source.title.clone())
        .collect();
    if json {
        println!(
            "{}",
            serde_json::json!({
                "entries": stats.total,
                "applications": stats.applications,
                "utilities": stats.utilities,
                "components": stats.components,
                "installed": stats.installed,
                "updates": stats.updates,
                "age_minutes": age_minutes.unwrap_or(0),
                "sources": sources,
                "downloads": checked
                    .iter()
                    .map(|(url, fetched, bytes)| serde_json::json!({
                        "url": *url,
                        "age_seconds": now.saturating_sub(*fetched),
                        "bytes": bytes,
                    }))
                    .collect::<Vec<_>>(),
            })
        );
        return;
    }

    println!(
        "catalogue: {} entries, built {} minutes ago",
        stats.total,
        age_minutes.unwrap_or(0)
    );
    println!(
        "  {} applications, {} system tools, {} components",
        stats.applications, stats.utilities, stats.components
    );
    println!(
        "  {} installed, {} with an update",
        stats.installed, stats.updates
    );
    println!("  from: {}", sources.join(", "));
    for (url, fetched, bytes) in &checked {
        println!(
            "{url}: checked {}s ago, {bytes} bytes",
            now.saturating_sub(*fetched)
        );
    }
}

/// The `--json` shape: the same facts, keyed, for the store's repository page.
#[derive(serde::Serialize)]
struct Json {
    entries: usize,
    applications: usize,
    utilities: usize,
    components: usize,
    installed: usize,
    updates: usize,
    catalog_bytes: u64,
    index_bytes: u64,
    downloaded_bytes: u64,
    took_ms: u128,
    sources: Vec<SourceJson>,
}

#[derive(serde::Serialize)]
struct SourceJson {
    key: String,
    url: Option<String>,
    change: &'static str,
    records: usize,
    bytes: u64,
    message: Option<String>,
}

impl Json {
    fn of(report: &Report) -> Self {
        Self {
            entries: report.entries,
            applications: report.applications,
            utilities: report.utilities,
            components: report.components,
            installed: report.installed,
            updates: report.updates,
            catalog_bytes: report.catalog_bytes,
            index_bytes: report.index_bytes,
            downloaded_bytes: report.downloaded_bytes,
            took_ms: report.took.as_millis(),
            sources: report
                .sources
                .iter()
                .map(|source| SourceJson {
                    key: source.key.clone(),
                    url: source.url.clone(),
                    change: match source.change {
                        Change::Updated => "updated",
                        Change::Unchanged => "unchanged",
                        Change::Cached => "cached",
                        Change::Failed => "failed",
                        Change::Skipped => "skipped",
                    },
                    records: source.records,
                    bytes: source.bytes,
                    message: source.message.clone(),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_a_refresh() {
        assert_eq!(
            Arguments::parse(std::iter::empty())
                .expect("no arguments")
                .command,
            Command::Refresh
        );
        assert!(!Arguments::default().offline);
        // A run somebody asked for is not gated by a preference, whoever asked: pressing
        // Refresh in the store has to refresh even with background checking switched off.
        assert!(!Arguments::default().unattended);
    }

    #[test]
    fn desktop_login_respects_background_preferences() {
        let login = Arguments::parse(["refresh", "--login"].into_iter().map(String::from)).unwrap();
        assert_eq!(login.command, Command::Refresh);
        assert!(login.login && login.unattended);
        let timer = Arguments::parse(["--unattended"].into_iter().map(String::from)).unwrap();
        assert!(timer.unattended && !timer.login);
    }

    #[test]
    fn a_switched_off_preference_stops_a_run_nobody_asked_for() {
        let mut prefs = Preferences::default();
        assert_eq!(
            permission(&prefs, false),
            Permission::Allowed,
            "the shipped defaults must not stop the login refresh"
        );
        prefs.check_at_login = false;
        assert_eq!(permission(&prefs, false), Permission::Refused);
        // The switch was read from the file, so the file was read: an unreadable file can
        // never be the reason for refusing, only for guessing.
        assert_eq!(permission(&prefs, true), Permission::Refused);
    }

    /// A preferences file that will not parse is the store's problem, not the login unit's:
    /// the refresh goes ahead on the defaults and says so, rather than the machine quietly
    /// going weeks without an index because one comma moved.
    #[test]
    fn a_preference_file_that_cannot_be_read_refreshes_on_the_defaults() {
        assert_eq!(
            permission(&Preferences::default(), true),
            Permission::Guessed
        );
    }

    #[test]
    fn the_options_are_read_and_the_rest_are_refused() {
        let args = Arguments::parse(
            [
                "status",
                "--offline",
                "--no-flatpak",
                "--unattended",
                "--arch=armhf",
                "--cache=/tmp/c",
            ]
            .iter()
            .map(|word| (*word).to_string()),
        )
        .expect("known options");
        assert_eq!(args.command, Command::Status);
        assert!(args.offline);
        assert!(args.no_flatpak);
        assert!(args.unattended);
        assert!(!args.login);
        assert_eq!(args.arch.as_deref(), Some("armhf"));
        assert_eq!(args.cache, Some(std::path::PathBuf::from("/tmp/c")));

        for word in ["--nonsense", "install", "--arch"] {
            assert!(
                Arguments::parse([word.to_string()].into_iter()).is_err(),
                "{word} is not something this program does"
            );
        }
    }

    #[test]
    fn a_repository_line_is_named_after_the_last_part_of_its_url() {
        let line = ufstore_apk::repositories::RepoLine {
            url: "https://dl-cdn.alpinelinux.org/alpine/v3.25/community".to_string(),
            tag: None,
            enabled: true,
            file: std::path::PathBuf::from("/etc/apk/repositories"),
            line_number: 3,
            origin: ufstore_core::Origin::Alpine,
            managed: false,
        };
        assert_eq!(title_of(&line), "community");
        assert_eq!(line.key(), "apk:community");
    }

    #[test]
    fn a_json_report_says_what_the_summary_says() {
        let report = Report {
            entries: 10,
            applications: 4,
            utilities: 1,
            components: 5,
            installed: 3,
            updates: 2,
            catalog_bytes: 100,
            index_bytes: 200,
            downloaded_bytes: 300,
            took: std::time::Duration::from_millis(400),
            ..Report::default()
        };
        let text = serde_json::to_string(&Json::of(&report)).expect("serialisable");
        assert!(text.contains("\"entries\":10"), "{text}");
        assert!(text.contains("\"took_ms\":400"));
        assert!(text.contains("\"sources\":[]"));
    }
}

fn tr(message: &str) -> String {
    if message.is_empty() {
        return String::new();
    }
    gettextrs::dgettext("uflinux-software", message)
}
