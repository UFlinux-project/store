//! The one repository file the store owns, and the edits it makes to it.
//!
//! apk reads its list from `/etc/apk/repositories` plus any `*.list` file in
//! `repositories.d`, so the store adds a file rather than editing one that belongs to
//! the distro. Removing the store then removes one file and leaves the system's own
//! lines exactly as they were, which is the whole reason this helper does not open
//! `/etc/apk/repositories` at all.
//!
//! [`ufstore_apk::repositories`] does the line-level work - read, change one line,
//! render - including the rule that a person's comments and tags go back out
//! unchanged. What is here is what needs root and the two rules that are this
//! helper's own: the file is created world-readable, because apk reads it as whoever
//! is installing and not as the person who wrote it; and a line the distro configured
//! is refused out loud rather than silently ignored, because a switch that does
//! nothing and says nothing is read as a broken switch.

use std::path::Path;
use std::path::PathBuf;

use ufstore_apk::repositories::EditableLine;
use ufstore_apk::repositories::Repositories;
use ufstore_apk::repositories::add;
use ufstore_apk::repositories::read_editable;
use ufstore_apk::repositories::remove;
use ufstore_apk::repositories::render;
use ufstore_apk::repositories::set_enabled;
use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::atomic;
use ufstore_core::paths;

use crate::request::RepositoryEdit;

/// The first line of a file the store created, so whoever reads it knows who wrote it
/// and what deleting it would cost.
const HEADER: &str = "# Repositories added by the UFLinux software centre.";

/// Makes one edit, and reports whether the file changed.
///
/// Writing goes through [`ufstore_core::atomic`], so a power cut during an enable
/// leaves the old list or the new one and never an empty file - an empty file means
/// no repositories at all, and a machine that cannot update is a worse surprise than
/// one that is a click behind.
pub fn apply(edit: &RepositoryEdit) -> Result<bool> {
    let path = file();
    let url = edit.url();
    let system = Repositories::load_from(&paths::apk_dir());
    let ours = system
        .lines()
        .iter()
        .any(|line| line.managed && same(line.url.as_str(), url));
    let theirs = system
        .lines()
        .iter()
        .any(|line| !line.managed && same(line.url.as_str(), url));
    match edit {
        // apk already reads that address, from whichever file listed it first, so
        // there is nothing to change and no reason to write the file again.
        RepositoryEdit::Add { .. } if ours || theirs => return Ok(false),
        // Enabling, disabling or removing something that is only in the distro's file
        // is a request the store must not quietly drop.
        _ if !ours && theirs => {
            return Err(Error::unsupported(format!(
                "{url} is configured in {}, and the store only edits its own file.",
                primary_file().display()
            )));
        }
        _ => {}
    }
    let mut lines = read_ours(&path)?;
    let changed = match edit {
        RepositoryEdit::Add { url } => add(&mut lines, url),
        RepositoryEdit::Remove { url } => remove(&mut lines, url),
        RepositoryEdit::Enable { url } => set_enabled(&mut lines, url, true),
        RepositoryEdit::Disable { url } => set_enabled(&mut lines, url, false),
    };
    if changed {
        atomic::write(&path, render(&lines).as_bytes(), 0o644)?;
    }
    Ok(changed)
}

/// The file the store owns.
pub fn file() -> PathBuf {
    paths::store_repo_list()
}

/// The file the store never writes, for the sentence that says so.
fn primary_file() -> PathBuf {
    paths::apk_dir().join("repositories")
}

/// The store's own lines, or a new file's header when there is no file yet. The
/// directory is created by the write, because no package in the distro ships it.
fn read_ours(path: &Path) -> Result<Vec<EditableLine>> {
    if path.exists() {
        return read_editable(path);
    }
    Ok(vec![EditableLine::Opaque(HEADER.to_string())])
}

/// Two addresses are the same repository when one is the other with a trailing slash,
/// which is the only difference apk itself ignores.
fn same(existing: &str, wanted: &str) -> bool {
    existing.trim_end_matches('/') == wanted.trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    const DISTRO: &str = "\
# UFLinux system repositories
https://dl-cdn.alpinelinux.org/alpine/v3.25/main
https://repo.uflinux.org/apk/v3.25/uflinux
";

    const APPS: &str = "https://repo.uflinux.org/apk/apps";

    /// A fixture `/etc` with the distro's own file in it and no `repositories.d`,
    /// which is what a machine looks like before the store has ever been opened.
    fn fixture(name: &str) -> PathBuf {
        let etc = crate::scratch(name).join("etc");
        let apk = etc.join("apk");
        std::fs::create_dir_all(&apk).expect("the fixture apk directory");
        std::fs::write(apk.join("repositories"), DISTRO).expect("the distro's file");
        unsafe { std::env::set_var("UFLINUX_SOFTWARE_ETC_DIR", &etc) };
        etc
    }

    fn body(path: &Path) -> String {
        std::fs::read_to_string(path).expect("the store's own file")
    }

    #[test]
    fn the_store_writes_its_own_file_world_readable_and_leaves_the_distro_s_alone() {
        let _serial = crate::fixture_lock();
        let etc = fixture("create");
        assert!(
            apply(&RepositoryEdit::Add {
                url: APPS.to_string()
            })
            .expect("an add")
        );
        let path = file();
        assert_eq!(path, etc.join("apk/repositories.d/uflinux-software.list"));
        let text = body(&path);
        assert!(text.starts_with(HEADER), "{text}");
        assert!(text.contains(&format!("{APPS}\n")), "{text}");
        // apk reads this file as whoever is installing, not as whoever wrote it.
        let mode = std::fs::metadata(&path)
            .expect("the file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
        // The file this helper must never have opened.
        assert_eq!(body(&etc.join("apk/repositories")), DISTRO);
        unsafe { std::env::remove_var("UFLINUX_SOFTWARE_ETC_DIR") };

        // An address apk already reads, from whichever file listed it first, is nothing
        // to write twice - and a trailing slash is the only difference apk ignores.
        let etc = fixture("already");
        let url = "https://dl-cdn.alpinelinux.org/alpine/v3.25/main/";
        assert!(
            !apply(&RepositoryEdit::Add {
                url: url.to_string()
            })
            .expect("a no-op"),
            "apk already reads that address"
        );
        assert!(
            !etc.join("apk/repositories.d").exists(),
            "nothing was created"
        );
        unsafe { std::env::remove_var("UFLINUX_SOFTWARE_ETC_DIR") };
    }

    #[test]
    fn a_line_the_store_added_can_be_disabled_and_a_distro_line_refuses() {
        let _serial = crate::fixture_lock();
        let etc = fixture("disable");
        apply(&RepositoryEdit::Add {
            url: APPS.to_string(),
        })
        .expect("an add");
        assert!(
            apply(&RepositoryEdit::Disable {
                url: APPS.to_string()
            })
            .expect("a disable")
        );
        // Commented, not deleted: the address is what a person chose and the switch is
        // what they are moving.
        let text = body(&file());
        assert!(text.contains(&format!("#{APPS}\n")), "{text}");
        assert!(
            apply(&RepositoryEdit::Enable {
                url: APPS.to_string()
            })
            .expect("an enable")
        );
        assert!(body(&file()).contains(&format!("{APPS}\n")));
        assert!(body(&etc.join("apk/repositories")).contains("alpine/v3.25/main"));

        assert!(
            apply(&RepositoryEdit::Remove {
                url: APPS.to_string()
            })
            .expect("a remove")
        );
        assert_eq!(
            body(&file()),
            format!("{HEADER}\n"),
            "the header stays for the next person"
        );
        // Removing what is already gone is nothing left to do, not a failure.
        assert!(
            !apply(&RepositoryEdit::Remove {
                url: APPS.to_string()
            })
            .expect("the second")
        );

        // Enabling or removing a line the distro configured is a request that must not
        // be quietly dropped: a switch that does nothing reads as a broken switch.
        let error = apply(&RepositoryEdit::Disable {
            url: "https://dl-cdn.alpinelinux.org/alpine/v3.25/main".to_string(),
        })
        .expect_err("the store does not own that line");
        let sentence = error.message();
        assert!(sentence.contains("/repositories"), "{sentence}");
        assert!(sentence.contains("its own file"), "{sentence}");
    }
}
