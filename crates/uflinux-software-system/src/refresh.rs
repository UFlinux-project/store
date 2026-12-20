//! The refresh helper, started as the person who asked rather than as root.
//!
//! `uflinux-software-refresh` writes the store's catalogue and index into
//! `$XDG_CACHE_HOME`, which belongs to whoever is sitting at the machine. Run as root
//! it would leave root-owned files in their cache, and the store's next refresh would
//! fail with a permission error that names neither this helper nor the fix. So the
//! child drops its privileges before it execs, and the only thing it inherits from
//! root is the right to do that.
//!
//! Dropping happens in the child, between the fork and the exec, where a failure can
//! still be reported to the parent as a failed spawn. A `gio::SubprocessLauncher`
//! child-setup hook cannot report anything, and a refresh that silently stayed root
//! is worse than one that did not start: it looks like it worked.

use std::ffi::CStr;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::thread::spawn;

use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::paths;

use crate::bus::Reporter;
use crate::request::Reply;

/// The account a uid belongs to, as far as this helper needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    uid: u32,
    name: String,
    home: PathBuf,
    gid: u32,
}

/// Looks one uid up in the system's own account database.
///
/// `getpwuid_r` rather than a parse of `/etc/passwd`: it is the same answer `su`
/// gives, including for an account that lives in a directory the store could not
/// guess, and it is the reason this helper can refuse a uid with no account instead of
/// starting a child with no home directory.
pub fn account(uid: u32) -> Option<Account> {
    let mut entry = libc::passwd {
        pw_name: std::ptr::null_mut(),
        pw_passwd: std::ptr::null_mut(),
        pw_uid: uid,
        pw_gid: 0,
        pw_gecos: std::ptr::null_mut(),
        pw_dir: std::ptr::null_mut(),
        pw_shell: std::ptr::null_mut(),
    };
    // 4 KiB is what `sysconf(_SC_GETPW_R_SIZE_MAX)` usually asks for and what every
    // real record fits; a bigger buffer costs a little stack and buys nothing.
    let mut buffer = vec![0u8; 4096];
    let mut found = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &raw mut entry,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &raw mut found,
        )
    };
    if status != 0 || found.is_null() {
        return None;
    }
    let text = |field: *mut libc::c_char| -> Option<String> {
        if field.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(field) }
                .to_str()
                .ok()
                .map(str::to_string)
        }
    };
    let home = text(entry.pw_dir)?;
    let name = text(entry.pw_name)?;
    if home.is_empty() || name.is_empty() {
        return None;
    }
    Some(Account {
        uid,
        name,
        home: PathBuf::from(home),
        gid: entry.pw_gid,
    })
}

/// The environment the child gets, in place of the helper's own.
///
/// Cleared rather than filtered: the helper runs as root, inherited from the bus
/// daemon, and an `LD_PRELOAD` or a `GCONV_PATH` in that environment would be read by
/// a program that is about to become an ordinary user's. What is set here is what the
/// refresh helper needs to find the right cache directory and nothing more.
pub fn environment(account: &Account) -> Vec<(String, String)> {
    let home = account.home.display().to_string();
    let uid = account.uid.to_string();
    vec![
        ("HOME".to_string(), home.clone()),
        ("USER".to_string(), account.name.clone()),
        ("LOGNAME".to_string(), account.name.clone()),
        ("UID".to_string(), uid.clone()),
        (
            "XDG_CACHE_HOME".to_string(),
            account.home.join(".cache").display().to_string(),
        ),
        (
            "XDG_CONFIG_HOME".to_string(),
            account.home.join(".config").display().to_string(),
        ),
        (
            "XDG_DATA_HOME".to_string(),
            account.home.join(".local/share").display().to_string(),
        ),
        // The runtime directory is what a session's own bus and its sockets live in;
        // the refresh helper contacts no bus, but a program it runs may.
        ("XDG_RUNTIME_DIR".to_string(), format!("/run/user/{uid}")),
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("LANG".to_string(), "C.UTF-8".to_string()),
    ]
}

/// The refresh helper to run: the built-in path, or the one the tests and a
/// development tree name.
pub fn helper_path() -> PathBuf {
    std::env::var_os(paths::REFRESH_HELPER_ENV)
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from(paths::REFRESH_HELPER), PathBuf::from)
}

/// Starts a refresh as `uid` and returns as soon as it is running.
///
/// Waiting here would hold the method call open for as long as the mirrors take, and
/// the page would have to show a spinner with no way to find out what arrived. The
/// child is reaped on a thread of its own, which is also what emits the `Done` signal.
pub fn start(uid: u32, report: &Reporter) -> Result<()> {
    let account = account(uid).ok_or_else(|| {
        Error::unsupported(format!(
            "There is no account {uid} on this machine to refresh as."
        ))
    })?;
    let program = helper_path();
    let mut command = Command::new(&program);
    command.env_clear().envs(environment(&account));
    let (gid, uid) = (account.gid, uid);
    unsafe {
        command.pre_exec(move || {
            // Supplementary groups go first and in full. A child that kept them would
            // still be in `audio` or `input` by way of a setuid-root parent, and a
            // program that writes one person's cache has no use for a device group.
            if libc::setgroups(0, std::ptr::null()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // Standard streams left alone on purpose: the child writes to the same journal the
    // helper does, which is where a refresh that failed for a reason neither of them
    // shows the page has to be found.
    let mut child = command.spawn().map_err(|error| {
        Error::io(
            ufstore_core::mark("starting the store's refresh helper"),
            std::io::Error::other(format!("{}: {error}", program.display())),
        )
    })?;
    let report = report.clone();
    spawn(move || {
        let reply = match child.wait() {
            Ok(status) if status.success() => Reply::ok(),
            Ok(_) => Reply::failed(ufstore_core::mark(
                "The store's refresh helper stopped before it finished. Its own output says what it was fetching.",
            )),
            Err(error) => Reply::failed(format!(
                "The refresh helper could not be waited for: {error}"
            )),
        };
        report.finished(&reply.finished("Refresh"));
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn someone() -> Account {
        Account {
            uid: 1000,
            name: "someone".to_string(),
            home: PathBuf::from("/home/someone"),
            gid: 1000,
        }
    }

    #[test]
    fn a_refresh_runs_as_the_account_behind_the_uid() {
        let root = account(0).expect("root exists on every system");
        assert_eq!(root.name, "root");
        assert_eq!(root.home, PathBuf::from("/root"));
        assert_eq!(root.gid, 0);
        // An uid the system does not know has no home to write a cache into, so the
        // refresh is refused rather than run as nobody.
        assert!(account(u32::MAX).is_none());

        // A build tree names its own helper, which is how the tests and a developer
        // running from a checkout avoid refreshing the installed one.
        let _serial = crate::fixture_lock();
        let built = crate::scratch("refresh-helper").join("uflinux-software-refresh");
        unsafe { std::env::set_var(paths::REFRESH_HELPER_ENV, &built) };
        assert_eq!(helper_path(), built);
        unsafe { std::env::remove_var(paths::REFRESH_HELPER_ENV) };
        assert_eq!(helper_path(), PathBuf::from(paths::REFRESH_HELPER));
    }

    #[test]
    fn the_environment_the_child_gets_names_its_own_directories_only() {
        let variables = environment(&someone());
        let get = |wanted: &str| {
            variables
                .iter()
                .find(|(key, _)| key == wanted)
                .map(|(_, value)| value.clone())
        };
        // The cache directory is the whole point of the exercise: root-owned files in a
        // person's cache make the next refresh fail with an error that names neither
        // this helper nor the fix.
        assert_eq!(get("HOME").as_deref(), Some("/home/someone"));
        assert_eq!(
            get("XDG_CACHE_HOME").as_deref(),
            Some("/home/someone/.cache")
        );
        assert_eq!(
            get("XDG_CONFIG_HOME").as_deref(),
            Some("/home/someone/.config")
        );
        assert_eq!(
            get("XDG_DATA_HOME").as_deref(),
            Some("/home/someone/.local/share")
        );
        assert_eq!(get("USER").as_deref(), Some("someone"));
        assert_eq!(get("XDG_RUNTIME_DIR").as_deref(), Some("/run/user/1000"));
        // The environment is cleared rather than filtered, so the two variables that
        // would be a hole coming from a root parent are simply not there, and `PATH`
        // cannot reach a home directory.
        assert!(get("LD_PRELOAD").is_none());
        assert!(get("GCONV_PATH").is_none());
        assert!(!get("PATH").expect("a path").contains("root"));
    }
}
