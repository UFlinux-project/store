//! What a request says, and what an answer says.
//!
//! One JSON object goes in and one comes back, so this module is the whole of the
//! helper's surface that a person can see. Two rules hold it together.
//!
//! The first is that a request this module cannot understand becomes a sentence, not
//! a panic and not a D-Bus error name. The page that sent the request is the only
//! thing that can explain why nothing happened, and an error name it has never seen
//! is worse than a line of text it can put on screen.
//!
//! The second is that names are checked here, before the fork, because the tools
//! this helper runs read their arguments as patterns and as option names. apk
//! matches a package name as a glob, so `*` would install whatever the mirror added
//! last week; a name starting with `-` is an option to a program whose argument
//! parser is not the portable one, and there is no portable way to say "options
//! stop here" to it. A shell is never involved, so the only thing a name can do is
//! name.

use serde_json::Map;
use serde_json::Value;

use ufstore_core::Error;
use ufstore_core::Result;

/// How many names one click may carry. The page's biggest button is a system
/// update, which arrives as `UpdateAll`; anything past this is a script, and a
/// script that names a thousand packages should find out it did rather than hold
/// apk's lock for an hour.
const MAX_PACKAGES: usize = 64;

/// Which package format a job is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Apk,
    Flatpak,
    /// The Updates page's one button, for both kinds at once.
    Both,
}

impl Format {
    /// Whether a job of this format touches one kind of package.
    pub fn covers(self, wanted: Self) -> bool {
        self == Self::Both || self == wanted
    }
}

/// The packages one job names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// apk names, in the order the page listed them.
    Apk { packages: Vec<String> },
    /// One flatpak ref, `name/arch/branch`. The remote is needed to install and
    /// nowhere else: a removal works out where a ref came from by itself.
    Flatpak {
        remote: Option<String>,
        reference: String,
    },
}

/// One edit of the file the store owns. See [`crate::repositories`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepositoryEdit {
    Add { url: String },
    Remove { url: String },
    Enable { url: String },
    Disable { url: String },
}

impl RepositoryEdit {
    pub fn url(&self) -> &str {
        match self {
            Self::Add { url }
            | Self::Remove { url }
            | Self::Enable { url }
            | Self::Disable { url } => url,
        }
    }
}

/// A flatpak remote, as `AddRemote` names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub url: Option<String>,
    pub title: Option<String>,
}

/// One parsed method call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Install(Target),
    InstallOfficial(Target),
    Remove(Target),
    Update(Target),
    UpdateAll(Format),
    AddRemote(Remote),
    RemoveRemote { name: String },
    Repository(RepositoryEdit),
    Refresh,
    Status,
}

impl Request {
    /// The method this came from, so the polkit action and the `Done` signal are
    /// derived from the job rather than passed alongside it and possibly wrong.
    pub fn method(&self) -> &'static str {
        match self {
            Self::Install(_) => "Install",
            Self::InstallOfficial(_) => "InstallOfficial",
            Self::Remove(_) => "Remove",
            Self::Update(_) => "Update",
            Self::UpdateAll(_) => "UpdateAll",
            Self::AddRemote(_) => "AddRemote",
            Self::RemoveRemote { .. } => "RemoveRemote",
            Self::Repository(_) => "SetRepository",
            Self::Refresh => "Refresh",
            Self::Status => "Status",
        }
    }

    /// Whether this is a transaction: work the helper does itself, start to finish,
    /// and the only kind that excludes another. apk holds a database lock and
    /// libflatpak refuses a second transaction on the same installation, so a job
    /// that arrives while one runs is refused here rather than failing two screens
    /// deep as a lock error. `Refresh` hands off to another process and `Status`
    /// changes nothing, so neither is a transaction.
    pub fn is_transaction(&self) -> bool {
        !matches!(self, Self::Refresh | Self::Status)
    }
}

/// Reads one method call.
pub fn parse(method: &str, raw: &str) -> Result<Request> {
    let object = body(method, raw)?;
    match method {
        "Install" => Ok(Request::Install(target(&object, true)?)),
        "InstallOfficial" => Ok(Request::InstallOfficial(target(&object, true)?)),
        "Remove" => Ok(Request::Remove(target(&object, false)?)),
        "Update" => Ok(Request::Update(target(&object, false)?)),
        "UpdateAll" => Ok(Request::UpdateAll(any_kind(&object)?)),
        "AddRemote" => Ok(Request::AddRemote(remote(&object)?)),
        "RemoveRemote" => {
            single_kind(&object, "RemoveRemote", "flatpak")?;
            Ok(Request::RemoveRemote {
                name: name(&object)?,
            })
        }
        "SetRepository" => Ok(Request::Repository(edit(&object)?)),
        "Refresh" => Ok(Request::Refresh),
        "Status" => Ok(Request::Status),
        other => Err(Error::parse(
            "request",
            format!("the system service has no method {other}"),
        )),
    }
}

/// The body, as an object. An empty string is allowed only where there is nothing
/// to name: a request to install nothing is a different thing from no request.
fn body(method: &str, raw: &str) -> Result<Map<String, Value>> {
    let text = raw.trim();
    if text.is_empty() {
        return if matches!(method, "UpdateAll" | "Refresh" | "Status") {
            Ok(Map::new())
        } else {
            Err(Error::parse(
                "request",
                format!("{method} needs a JSON object saying what to change"),
            ))
        };
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|error| Error::parse("request", format!("could not be read as JSON: {error}")))?;
    value.as_object().cloned().ok_or_else(|| {
        Error::parse(
            "request",
            "is not a JSON object, so nothing can be read out of it",
        )
    })
}

/// The packages or the ref, once `kind` has said which kind of thing it is.
fn target(object: &Map<String, Value>, install: bool) -> Result<Target> {
    match kind(object)? {
        Format::Apk => Ok(Target::Apk {
            packages: packages(object)?,
        }),
        Format::Flatpak => {
            let reference = text(object, "ref").ok_or_else(|| {
                Error::parse(
                    "request",
                    "a flatpak job names the ref to change, as name/arch/branch",
                )
            })?;
            if !valid_reference(&reference) {
                return Err(Error::parse(
                    "request",
                    format!("{reference} is not a flatpak ref: three parts, name/arch/branch"),
                ));
            }
            let remote = match text(object, "remote") {
                None => None,
                Some(remote) if valid_remote(&remote) => Some(remote),
                Some(remote) => {
                    return Err(Error::parse(
                        "request",
                        format!("{remote} is not a name a flatpak remote can have"),
                    ));
                }
            };
            if install && remote.is_none() {
                return Err(Error::parse(
                    "request",
                    "a flatpak install says which remote it comes from",
                ));
            }
            Ok(Target::Flatpak { remote, reference })
        }
        Format::Both => Err(Error::parse(
            "request",
            "apk and flatpak at once is a request to update everything",
        )),
    }
}

/// The `packages` array of an apk job.
fn packages(object: &Map<String, Value>) -> Result<Vec<String>> {
    let given = object
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::parse("request", "an apk job lists package names as an array"))?;
    if given.is_empty() || given.len() > MAX_PACKAGES {
        return Err(Error::parse(
            "request",
            format!(
                "wants between 1 and {MAX_PACKAGES} package names and got {}",
                given.len()
            ),
        ));
    }
    given
        .iter()
        .map(|value| match value {
            Value::String(name) if valid_package(name) => Ok(name.clone()),
            other => Err(Error::parse(
                "request",
                format!("{other} is not a package name the store will ask apk for"),
            )),
        })
        .collect()
}

fn remote(object: &Map<String, Value>) -> Result<Remote> {
    single_kind(object, "AddRemote", "flatpak")?;
    let name = name(object)?;
    let url = match text(object, "url") {
        None => None,
        Some(url) if valid_url(&url) => Some(url),
        Some(url) => {
            return Err(Error::parse(
                "request",
                format!("{url} is not an address a remote can be fetched from"),
            ));
        }
    };
    let title = text(object, "title")
        .filter(|title| title.len() <= 128 && !title.contains(char::is_control));
    Ok(Remote { name, url, title })
}

fn name(object: &Map<String, Value>) -> Result<String> {
    let name = text(object, "name")
        .ok_or_else(|| Error::parse("request", "a remote is named, and this one is not"))?;
    if valid_remote(&name) {
        Ok(name)
    } else {
        Err(Error::parse(
            "request",
            format!("{name} is not a name a flatpak remote can have"),
        ))
    }
}

fn edit(object: &Map<String, Value>) -> Result<RepositoryEdit> {
    single_kind(object, "SetRepository", "apk")?;
    let operation = text(object, "operation").ok_or_else(|| {
        Error::parse(
            "request",
            "a repository edit says what to do: add, remove, enable or disable",
        )
    })?;
    let url = text(object, "url")
        .ok_or_else(|| Error::parse("request", "a repository edit names one repository address"))?;
    if !valid_url(&url) {
        return Err(Error::parse(
            "request",
            format!("{url} is not an address apk can read as a repository"),
        ));
    }
    match operation.as_str() {
        "add" => Ok(RepositoryEdit::Add { url }),
        "remove" => Ok(RepositoryEdit::Remove { url }),
        "enable" => Ok(RepositoryEdit::Enable { url }),
        "disable" => Ok(RepositoryEdit::Disable { url }),
        other => Err(Error::parse(
            "request",
            format!("{other} is not something the store can do to a repository"),
        )),
    }
}

/// The `kind` field, which a job that changes something has to carry: the helper
/// cannot guess whether `vim` means an apk package or a flatpak whose id happens to
/// look like one.
fn kind(object: &Map<String, Value>) -> Result<Format> {
    match object.get("kind") {
        None => Err(Error::parse(
            "request",
            "says what to change but not what kind of thing to change: apk or flatpak",
        )),
        // `both` is a real thing to mean, just not here, and the honest answer says so.
        Some(value) if value.as_str() == Some("both") => Err(Error::parse(
            "request",
            "apk and flatpak at once is a request to update everything, not one to change a named package",
        )),
        Some(value) => format_of(value),
    }
}

/// The same, where leaving `kind` out means both kinds.
fn any_kind(object: &Map<String, Value>) -> Result<Format> {
    match object.get("kind") {
        None => Ok(Format::Both),
        Some(value) if value.as_str() == Some("both") => Ok(Format::Both),
        Some(value) => format_of(value),
    }
}

fn format_of(value: &Value) -> Result<Format> {
    match value.as_str() {
        Some("apk") => Ok(Format::Apk),
        Some("flatpak") => Ok(Format::Flatpak),
        _ => Err(Error::parse(
            "request",
            "names a kind of package neither apk nor flatpak knows about",
        )),
    }
}

/// A method that is about one kind anyway may say so, but may not contradict itself.
fn single_kind(object: &Map<String, Value>, method: &str, expected: &str) -> Result<()> {
    match object.get("kind") {
        None => Ok(()),
        Some(value) if value.as_str() == Some(expected) => Ok(()),
        Some(_) => Err(Error::parse(
            "request",
            format!("{method} changes one {expected} thing and the request says otherwise"),
        )),
    }
}

fn text(object: &Map<String, Value>, key: &str) -> Option<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Whether apk would read `name` as one package rather than as an option, a glob or
/// a pattern. `@edge/nginx` is in, because a tagged repository is how a person asks
/// for the testing copy of one package.
pub fn valid_package(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-=~:/@".contains(&byte))
}

/// A flatpak ref is `name/arch/branch` and the name is a reverse-domain id, so a
/// ref with two parts or a name without a dot is a mistake rather than an old form.
pub fn valid_reference(reference: &str) -> bool {
    let parts: Vec<&str> = reference.split('/').collect();
    reference.len() <= 256
        && parts.len() == 3
        && parts[0].contains('.')
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
        })
}

/// A remote name becomes a file in the installation's `repo/config.d`, so no slash,
/// and no `.` or `..`, which are where a name stops naming anything.
pub fn valid_remote(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
}

/// A repository address, as one line of a file apk reads: `#` starts a comment and
/// whitespace ends the address, so neither may appear inside one. A bare path is
/// allowed because a local mirror is a directory, and apk reads it that way.
pub fn valid_url(url: &str) -> bool {
    let addressed = ["https://", "http://", "file://"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
        || url.starts_with('/');
    addressed
        && url.len() <= 512
        && !url.contains('#')
        && !url.contains(char::is_whitespace)
        && !url.contains(char::is_control)
}

/// The answer to a method call: `{"ok":true}` and whatever the page should know, or
/// `{"ok":false,"error":"a sentence"}`.
///
/// One type for both the reply and the `Done` signal, so the two cannot disagree
/// about whether a job worked.
#[derive(Clone, Debug)]
pub struct Reply {
    fields: Map<String, Value>,
}

impl Reply {
    pub fn ok() -> Self {
        let mut fields = Map::new();
        fields.insert("ok".to_string(), true.into());
        Self { fields }
    }

    /// A failure with no sentence is not a failure the page can show, so an empty
    /// one becomes the shortest honest thing there is.
    pub fn failed(message: impl Into<String>) -> Self {
        let sentence = {
            let given = message.into();
            if given.trim().is_empty() {
                ufstore_core::mark("Nothing happened.").to_string()
            } else {
                given
            }
        };
        let mut fields = Map::new();
        fields.insert("ok".to_string(), false.into());
        fields.insert("error".to_string(), sentence.into());
        Self { fields }
    }

    pub fn from_error(error: &Error) -> Self {
        Self::failed(error.message())
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.fields.insert(key.to_string(), value.into());
        self
    }

    /// Everything one method wants the page to know beyond `ok`.
    pub fn also(mut self, extra: Map<String, Value>) -> Self {
        self.fields.extend(extra);
        self
    }

    pub fn is_ok(&self) -> bool {
        self.fields
            .get("ok")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn to_json(&self) -> String {
        write(&self.fields)
    }

    /// The `Done` signal for this answer: the same object, plus what it was about,
    /// so a page with three jobs running can tell which one ended.
    pub fn finished(&self, method: &str) -> String {
        let mut fields = self.fields.clone();
        fields.insert("method".to_string(), method.into());
        write(&fields)
    }
}

fn write(fields: &Map<String, Value>) -> String {
    serde_json::to_string(fields).unwrap_or_else(|_| {
        // Only a value that cannot be serialised gets here, which is a bug rather
        // than a condition, and a page reading it should still see a failure. The
        // sentence is marked because a page shows what this field holds.
        format!(
            "{{\"ok\":false,\"error\":\"{}\"}}",
            ufstore_core::mark("The answer could not be written.")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(method: &str, raw: &str) -> String {
        match parse(method, raw) {
            Ok(job) => panic!("{method} accepted {job:?}"),
            Err(error) => error.message(),
        }
    }

    /// Everything a well-formed request looks like, in one place: the shape the page
    /// sends and the job that comes out the other side.
    #[test]
    fn a_request_names_the_work_and_the_kind_of_package_to_change() {
        let job = parse(
            "Install",
            r#"{"kind":"apk","packages":["vim","neovim","@edge/htop"]}"#,
        )
        .expect("a plain package list");
        assert_eq!(
            job,
            Request::Install(Target::Apk {
                packages: vec![
                    "vim".to_string(),
                    "neovim".to_string(),
                    "@edge/htop".to_string()
                ],
            })
        );
        assert!(job.is_transaction());
        assert_eq!(job.method(), "Install");

        // The Updates page's one button, for both formats at once, with nothing to name.
        assert_eq!(
            parse("UpdateAll", "").expect("no kind means both"),
            Request::UpdateAll(Format::Both)
        );
        assert!(matches!(
            parse("UpdateAll", r#"{"kind":"apk"}"#),
            Ok(Request::UpdateAll(Format::Apk))
        ));
        assert!(Format::Both.covers(Format::Flatpak));
        assert!(!Format::Apk.covers(Format::Flatpak));

        assert_eq!(
            parse(
                "SetRepository",
                r#"{"operation":"disable","url":"https://repo.uflinux.org/apk/apps"}"#
            )
            .expect("a disable"),
            Request::Repository(RepositoryEdit::Disable {
                url: "https://repo.uflinux.org/apk/apps".to_string(),
            })
        );
        // A local mirror is a directory, and apk reads it as one.
        assert!(
            parse(
                "SetRepository",
                r#"{"operation":"add","url":"/srv/mirror/apps"}"#
            )
            .is_ok()
        );

        // Only a job with nothing to name may be asked for with an empty body.
        assert_eq!(
            parse("Status", "  ").expect("nothing to say").method(),
            "Status"
        );
        assert!(parse("Refresh", "{}").is_ok());
        assert!(
            !parse("Refresh", "").expect("a refresh").is_transaction(),
            "and it does not exclude another job"
        );
    }

    /// The names are checked before the fork, because apk reads one as a glob and a
    /// leading dash as an option, and because a remote name becomes a file name.
    #[test]
    fn a_request_refuses_a_name_the_package_tool_would_read_as_something_else() {
        for raw in [
            r#"{"kind":"apk","packages":["-no-interactive"]}"#,
            r#"{"kind":"apk","packages":["vim*"]}"#,
            r#"{"kind":"apk","packages":["vim; reboot"]}"#,
            r#"{"kind":"apk","packages":[]}"#,
            r#"{"kind":"apk","packages":["vim",3]}"#,
            r#"{"kind":"apk"}"#,
        ] {
            assert!(
                parse("Install", raw).is_err(),
                "apk should not be asked for {raw}"
            );
        }
        for reference in [
            r#"{"kind":"flatpak","ref":"org.gnome.Calculator"}"#,
            r#"{"kind":"flatpak","ref":"org.gnome.Calculator/x86_64/stable/extra"}"#,
            r#"{"kind":"flatpak","ref":"notaref/x86_64/stable"}"#,
            r#"{"kind":"flatpak","ref":"org.gnome.Calculator/x86_64/../.."}"#,
        ] {
            assert!(
                parse("Remove", reference).is_err(),
                "not a ref: {reference}"
            );
        }
        assert!(valid_remote("flathub") && valid_remote("uflinux-system"));
        for name in ["..", "flathub/../evil", "/flathub", "-remote", "two words"] {
            assert!(!valid_remote(name), "{name} would be a path, not a remote");
        }

        // A kind is not a guess, an operation is not free-form, and an address holding
        // a `#` ends the line at the `#` when apk reads it back.
        assert!(refused("Install", r#"{"packages":["vim"]}"#).contains("apk or flatpak"));
        assert!(refused("Install", r#"{"kind":"deb","packages":["vim"]}"#).contains("kind"));
        assert!(
            refused(
                "SetRepository",
                r#"{"operation":"rename","url":"https://x/y"}"#
            )
            .contains("rename")
        );
        assert!(
            refused(
                "SetRepository",
                r#"{"operation":"add","url":"https://x/y#tag"}"#
            )
            .contains("#tag")
        );
        assert!(refused("RemoveRemote", r#"{"kind":"apk","name":"flathub"}"#).contains("flatpak"));
        assert!(refused("Install", "").contains("Install"));
        assert!(refused("Install", "[").contains("JSON"));
        assert!(refused("Install", "[]").contains("object"));
    }

    #[test]
    fn a_flatpak_install_names_the_remote_it_comes_from_and_a_removal_need_not() {
        let job = parse(
            "Install",
            r#"{"kind":"flatpak","remote":"flathub","ref":"org.gnome.Calculator/x86_64/stable"}"#,
        )
        .expect("a ref and a remote");
        let Request::Install(Target::Flatpak { remote, reference }) = job else {
            panic!("the wrong target came back from {job:?}");
        };
        assert_eq!(remote.as_deref(), Some("flathub"));
        assert_eq!(reference, "org.gnome.Calculator/x86_64/stable");
        // A removal works out where a ref came from by itself.
        assert!(
            parse(
                "Remove",
                r#"{"kind":"flatpak","ref":"org.gnome.Calculator/x86_64/stable"}"#
            )
            .is_ok()
        );
        assert!(
            refused("Install", r#"{"kind":"flatpak","ref":"a.b/x86_64/stable"}"#)
                .contains("remote")
        );
        // Both formats at once is a request to update everything, not to install.
        assert!(refused("Install", r#"{"kind":"both","packages":["vim"]}"#).contains("update"));
    }

    #[test]
    fn an_answer_says_what_happened_in_words_the_page_can_show() {
        assert_eq!(Reply::ok().to_json(), r#"{"ok":true}"#);
        assert_eq!(
            Reply::ok().with("changed", true).to_json(),
            r#"{"ok":true,"changed":true}"#
        );
        assert!(Reply::ok().is_ok());

        let reply = Reply::failed("apk said: unable to select packages");
        assert!(!reply.is_ok());
        let answer: Value = serde_json::from_str(&reply.to_json()).expect("one JSON object");
        assert_eq!(answer["ok"], Value::from(false));
        assert!(
            answer["error"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty()),
            "a failure with no sentence is not a failure the page can show"
        );
        // An error that arrived with no words of its own still has to be shown as something.
        let blank: Value = serde_json::from_str(&Reply::failed("  ").to_json()).expect("JSON");
        assert!(blank["error"].as_str().is_some_and(|text| !text.is_empty()));

        // The `Done` signal is the same answer plus what it was about, so the two
        // cannot disagree about whether the job worked.
        let signal: Value = serde_json::from_str(&reply.finished("Install")).expect("JSON");
        assert_eq!(signal["ok"], answer["ok"]);
        assert_eq!(signal["error"], answer["error"]);
        assert_eq!(signal["method"], Value::from("Install"));

        // Quotes and newlines survive being turned into JSON once, not twice.
        let awkward = Reply::failed("apk rejected \"weird\" name\nsecond line");
        let value: Value = serde_json::from_str(&awkward.to_json()).expect("still one object");
        assert_eq!(
            value["error"].as_str().expect("the message"),
            "apk rejected \"weird\" name\nsecond line"
        );
    }
}
