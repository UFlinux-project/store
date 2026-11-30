//! The arguments, read as a sentence rather than as a stream of tokens.
//!
//! The store answers `appstream://` links, which means an argument can arrive from a desktop
//! launcher, a browser, or a script rather than from a person who read a manual page. Three
//! consequences follow, and all three are here rather than spread through the startup path: the
//! grammar is one function over a list of strings, so it can be read and argued with; a reference
//! to something the store does not have is one sentence on standard error and no window, because
//! a window is the wrong place to report that you typed `--colour`; and an id that is well formed
//! but unknown is *not* an error at all, since the catalogue is a list this machine happens to
//! have and not the list of everything.
//!
//! GLib is given nothing to parse. It reads a bare `--install` as a relative path and hands back a
//! `file:` URI for it, which is a reasonable rule for a text editor and a wrong one here, so
//! [`Invocation::uris`] spells out what GLib is allowed to see and the rest travels with the
//! parsed answer.

/// What the arguments ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invocation {
    /// Nothing was named: open on Explore, which is what somebody who double-clicks an icon wants.
    Explore,
    /// One application's page, with the page's own button pressed once it is up when `install`
    /// says so. The install goes through the button and not through a second code path, so the
    /// scope preference and the source priority are the ones the person would have got by clicking.
    Component {
        id: String,
        install: bool,
        /// The other applications the same command named. The store shows one page, so these are
        /// reported rather than opened; see [`one_at_a_time`].
        also: Vec<String>,
    },
    /// `--help`: the usage, on standard output, and a successful exit.
    Help,
    /// `--version`, same.
    Version,
    /// An argument that is not one of ours, or one that names nothing. The sentence is the whole
    /// report and goes on standard error, and no window opens, because a window that opens before
    /// a mistake is reported has to be closed twice.
    Reject(String),
}

impl Invocation {
    /// The arguments GLib is given, which are the application's name and then one `appstream://`
    /// link per application named. A link is the only shape that survives being passed to a running
    /// instance: the desktop's `x-scheme-handler` registration sends the same thing, so the first
    /// invocation and the fifth take the same road into the same window.
    pub fn uris(&self, program: &str) -> Vec<String> {
        let mut argv = vec![program.to_string()];
        if let Self::Component { id, install, also } = self {
            argv.push(link(id, *install));
            argv.extend(also.iter().map(|id| link(id, false)));
        }
        argv
    }
}

/// The usage, in the shape `--help` has trained people to read.
pub const USAGE: &str = "\
Usage: uflinux-software [OPTION…] [appstream://COMPONENT]

Opens the software store. A component id, or an appstream:// link naming one, opens
that application's page instead of the browse list. A link may carry ?install=1, which
is what --install writes; the page's own confirmation still applies.

Options:
  -h, --help           Show this help
  -V, --version        Show the version
      --show ID        Open the page of one application
      --install ID     Open that page and install the application
";

/// The version line. The version is the crate's, because a binary that reports a version nobody
/// built is worse than one that reports nothing.
pub fn version() -> String {
    format!("uflinux-software {}", env!("CARGO_PKG_VERSION"))
}

/// Reads `arguments`, which are the command line after its own name.
pub fn parse(arguments: &[String]) -> Invocation {
    let Some(first) = arguments.first() else {
        return Invocation::Explore;
    };
    match first.as_str() {
        "--help" | "-h" => return Invocation::Help,
        "--version" | "-V" => return Invocation::Version,
        _ if first.starts_with('-') && first != "--show" && first != "--install" => {
            return Invocation::Reject(not_an_option(first));
        }
        _ => {}
    }

    // `--show` and `--install` name the application in the argument after them, so that a path or
    // an id beginning with a dash cannot become an option by accident. Without the flag the first
    // argument is the reference itself, which is what a launcher sends.
    let (reference, rest) = if first == "--show" || first == "--install" {
        let Some(second) = arguments.get(1) else {
            return Invocation::Reject(needs_an_id(first));
        };
        if second.starts_with('-') {
            return Invocation::Reject(not_an_option(second));
        }
        (second, &arguments[1..])
    } else {
        (first, arguments)
    };

    let Some(id) = component_of(reference) else {
        return Invocation::Reject(names_nothing(reference));
    };
    let install = first == "--install";
    let mut also = Vec::new();
    for extra in &rest[1..] {
        if extra.starts_with('-') {
            return Invocation::Reject(not_an_option(extra));
        }
        let Some(id) = component_of(extra) else {
            return Invocation::Reject(names_nothing(extra));
        };
        also.push(id);
    }
    Invocation::Component { id, install, also }
}

/// The application an argument names, or `None` when it names nothing.
///
/// Three shapes arrive: a link (`appstream://org.gimp.GIMP`), the same link with a parameter on
/// the end (`?distro=fedora`, which says where the link was clicked and is not part of any id),
/// and the id typed by hand with no scheme at all. Percent-escapes are undone because a component
/// id is a URI path segment and whoever wrote the link may have escaped its dots. A slash rules a
/// reference out on purpose: `appstream://` links and ids never contain one, so an argument that
/// does is a path, and a path is a file, and this store does not open files.
pub fn component_of(reference: &str) -> Option<String> {
    let rest = match reference.strip_prefix("appstream://") {
        Some(rest) => rest,
        None => reference,
    };
    // A parameter or a fragment ends the id, whichever comes first.
    let id = rest
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let id = unescape(id);
    if id.is_empty() || id.contains('/') {
        return None;
    }
    Some(id)
}

/// The sentence about the applications a command named and this window will not show. The store
/// has one page at a time, and the person who asked for two should hear that instead of finding
/// out by looking for the second one.
pub fn one_at_a_time(rest: &[String]) -> Option<String> {
    let (first, rest) = rest.split_first()?;
    let list = if rest.is_empty() {
        first.clone()
    } else {
        format!("{}, {}", first, rest.join(", "))
    };
    Some(format!(
        "This store shows one application at a time, so {list} was left closed."
    ))
}

/// The link for an id, which is the only form of an argument worth handing to GLib.
///
/// `--install` travels as a parameter on the link rather than as a second channel, because the
/// link is the only part of an invocation that reaches a window already on screen: GLib's `open`
/// signal carries files and a hint, not the sender's flags, and a bare `--install` would be read
/// as a path. So the first invocation and the fifth carry their intention in the same place, and
/// one line in the open handler reads it. The parameter asks for what the page's button asks for,
/// which means it is the button's confirmation and the helper's authorisation that decide, not
/// whoever wrote the link.
fn link(id: &str, install: bool) -> String {
    if install {
        format!("appstream://{id}?install=1")
    } else {
        format!("appstream://{id}")
    }
}

/// Whether a reference asks for the install as well as the page. `install=0` is understood, so
/// that a link written by a program that knows the parameter can say no rather than leaving it
/// off and being read as silence by a later version of this code.
pub fn wants_install(reference: &str) -> bool {
    let Some(at) = reference.find(['?', '#']) else {
        return false;
    };
    // Whatever follows the `#` is read as part of the query too, since a reference with both a
    // parameter and a fragment is unusual enough that the difference costs nothing to ignore.
    let query = &reference[at + 1..];
    query.split('&').any(|pair| {
        let (name, value) = match pair.split_once('=') {
            Some(parts) => parts,
            None => (pair, "1"),
        };
        name == "install" && matches!(value, "1" | "true")
    })
}

fn not_an_option(word: &str) -> String {
    format!("{word:?} is not an option this store has; --help lists the ones it does.")
}

fn needs_an_id(flag: &str) -> String {
    format!("{flag} names an application and needs one after it, as in {flag} org.gimp.GIMP.")
}

fn names_nothing(reference: &str) -> String {
    format!(
        "{reference:?} names no application; a reference is a component id, optionally written as \
         appstream:// followed by that id."
    )
}

/// Percent-escapes undone, leaving a `%` that does not begin a pair alone. A component id is
/// letters, digits, dots, dashes and underscores, so a decoded escape is one ASCII byte and can
/// never land in the middle of a character.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push(hi << 4 | lo);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use gio::prelude::*;

    use super::*;

    fn arguments(arguments: &[&str]) -> Vec<String> {
        arguments.iter().map(|word| (*word).to_string()).collect()
    }

    fn named(id: &str) -> Invocation {
        Invocation::Component {
            id: id.to_string(),
            install: false,
            also: Vec::new(),
        }
    }

    #[test]
    fn an_id_typed_by_hand_and_a_link_are_the_same_request() {
        assert_eq!(
            parse(&arguments(&["org.gimp.GIMP"])),
            named("org.gimp.GIMP")
        );
        assert_eq!(
            parse(&arguments(&["appstream://org.gimp.GIMP"])),
            named("org.gimp.GIMP")
        );
        assert_eq!(
            parse(&arguments(&["--show", "org.gimp.GIMP"])),
            named("org.gimp.GIMP")
        );
        assert_eq!(
            parse(&arguments(&["--install", "org.gimp.GIMP"])),
            Invocation::Component {
                id: "org.gimp.GIMP".to_string(),
                install: true,
                also: Vec::new(),
            }
        );
        assert_eq!(parse(&arguments(&[])), Invocation::Explore);
    }

    #[test]
    fn a_link_is_unescaped_and_a_parameter_on_its_end_is_not_part_of_the_id() {
        assert_eq!(
            component_of("appstream://org%2Egnome%2EWeather"),
            Some("org.gnome.Weather".to_string()),
            "a component id is a URI path segment, so its dots may arrive escaped"
        );
        assert_eq!(
            component_of("appstream://org.gimp.GIMP?distro=fedora"),
            Some("org.gimp.GIMP".to_string()),
            "the parameter says where the link was clicked, not which application it is"
        );
        assert_eq!(
            component_of("appstream://org.gimp.GIMP/"),
            Some("org.gimp.GIMP".to_string()),
            "a trailing slash is how a launcher writes a link, not part of the id"
        );
        assert_eq!(
            component_of("file:///home/anyone/notes.txt"),
            None,
            "a path is a file, and this store does not open files"
        );
    }

    #[test]
    fn a_reference_to_nothing_and_an_option_there_is_not_are_each_one_sentence() {
        for reference in ["appstream://", "appstream://?distro=fedora", ""] {
            let Invocation::Reject(sentence) = parse(&arguments(&[reference])) else {
                panic!("{reference:?} names nothing and has to say so");
            };
            assert!(
                sentence.ends_with('.'),
                "the report is a sentence, not a usage dump: {sentence}"
            );
        }
        let Invocation::Reject(sentence) = parse(&arguments(&["--colour", "pink"])) else {
            panic!("there is no --colour");
        };
        assert!(
            sentence.contains("--help"),
            "a person who guessed an option is pointed at the list of them: {sentence}"
        );
        assert!(matches!(
            parse(&arguments(&["--install"])),
            Invocation::Reject(_)
        ));
    }

    #[test]
    fn the_first_application_is_opened_and_the_rest_are_named_in_the_same_sentence() {
        let Invocation::Component { id, also, .. } = parse(&arguments(&[
            "appstream://org.gimp.GIMP",
            "appstream://org.gnome.Maps",
            "org.inkscape.Inkscape",
        ])) else {
            panic!("three references, the first of which is the page to open");
        };
        assert_eq!(id, "org.gimp.GIMP");
        assert_eq!(also, vec!["org.gnome.Maps", "org.inkscape.Inkscape"]);
        let notice = one_at_a_time(&also).expect("two of them were left closed");
        assert!(notice.contains("org.gnome.Maps") && notice.contains("org.inkscape.Inkscape"));

        // What GLib is asked to open, and therefore what a running instance is sent: one link per
        // application, so the second invocation of a desktop link reaches the window it belongs to.
        // The install wish rides on the link, because nothing else about an invocation crosses over
        // to a window that is already running.
        let argv = parse(&arguments(&["--install", "org.gimp.GIMP"])).uris("uflinux-software");
        assert_eq!(
            argv,
            vec!["uflinux-software", "appstream://org.gimp.GIMP?install=1"]
        );
        // A page named as an extra is not installed, only opened, so its link carries no wish.
        let argv = parse(&arguments(&[
            "--install",
            "org.gimp.GIMP",
            "org.gnome.Maps",
        ]))
        .uris("uflinux-software");
        assert_eq!(
            argv,
            vec![
                "uflinux-software",
                "appstream://org.gimp.GIMP?install=1",
                "appstream://org.gnome.Maps",
            ]
        );
    }

    /// The two halves of one question, checked together: what `--install` writes and what an open
    /// window reads have to agree, or a second invocation opens a page and stays silent about the
    /// flag it was given.
    #[test]
    fn the_wish_to_install_survives_the_link() {
        let argv = parse(&arguments(&["--install", "org.gimp.GIMP"])).uris("uflinux-software");
        let link = argv.get(1).expect("one link for one application");
        assert!(
            wants_install(link),
            "what --install wrote is not what the window reads: {link}"
        );
        assert_eq!(
            component_of(link),
            Some("org.gimp.GIMP".to_string()),
            "the parameter must not become part of the id"
        );

        assert!(wants_install("appstream://org.gimp.GIMP?install=true"));
        assert!(wants_install(
            "appstream://org.gimp.GIMP?distro=fedora&install=1"
        ));
        assert!(
            !wants_install("appstream://org.gimp.GIMP"),
            "a plain link opens a page and installs nothing"
        );
        assert!(
            !wants_install("appstream://org.gimp.GIMP?install=0"),
            "a link can say no, and no has to be read as no"
        );
        assert!(
            !wants_install("appstream://org.gimp.GIMP?distro=fedora"),
            "someone else's parameter is not ours to honour"
        );

        // The same trip a desktop launcher takes, through the type the handler is handed.
        let file = gio::File::for_commandline_arg("appstream://org.gimp.GIMP?install=1");
        assert!(wants_install(file.uri().as_str()));
    }

    #[test]
    fn help_and_version_are_answers_rather_than_windows() {
        assert_eq!(parse(&arguments(&["--help"])), Invocation::Help);
        assert_eq!(parse(&arguments(&["-h"])), Invocation::Help);
        assert_eq!(parse(&arguments(&["--version"])), Invocation::Version);
        assert!(USAGE.contains("--install"));
        assert!(version().starts_with("uflinux-software "));
    }

    #[test]
    fn a_link_survives_being_handed_to_gio_as_the_uri_it_is() {
        // The `open` handler is handed `GFile`s, not strings, and the whole scheme registration
        // rests on `appstream://org.gimp.GIMP` still reading that way on the other side.
        let file = gio::File::for_commandline_arg("appstream://org.gimp.GIMP");
        assert_eq!(
            component_of(file.uri().as_str()),
            Some("org.gimp.GIMP".to_string())
        );
    }
}
