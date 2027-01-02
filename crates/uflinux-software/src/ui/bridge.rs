//! Per-user presets never enter the privileged APK or Flatpak catalogues.
//! Only the fixed Bridge package name crosses the system bus.
use super::{
    Store, helper_said, mark,
    row::{IconSpec, RowData},
    system::Call,
    worker::Which,
};
use crate::tr;
use adw::prelude::*;
use std::{path::PathBuf, process::Command};

#[derive(Clone, Copy)]
struct Preset {
    id: &'static str,
    component: &'static str,
    name: &'static str,
}
const STEAM: Preset = Preset {
    id: "steam",
    component: "com.valvesoftware.steam",
    name: "Steam",
};
const EPIC: Preset = Preset {
    id: "epic-games",
    component: "org.uflinux.bridge.epicgames",
    name: mark("Epic Games Launcher (Preview)"),
};
fn presets(arch: &str) -> &'static [Preset] {
    match arch {
        "aarch64" | "riscv64" | "powerpc64" | "ppc64le" => &[STEAM, EPIC],
        "x86_64" => &[EPIC],
        _ => &[],
    }
}
const HOST: &str = std::env::consts::ARCH;
const BRIDGE: &str = "/usr/bin/uflinux-bridge";
const CTL: &str = "/usr/bin/uflinux-bridgectl";

fn installations() -> Vec<(String, String)> {
    if !std::path::Path::new(CTL).is_file() {
        return Vec::new();
    }
    let Ok(output) = Command::new(CTL).arg("installed-presets").output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    serde_json::from_slice::<Vec<(String, String)>>(&output.stdout).unwrap_or_default()
}

pub(super) fn include(
    rows: &mut Vec<RowData>,
    total: &mut usize,
    which: Which,
    query: &str,
    category: Option<&str>,
    steam_in_catalog: bool,
) {
    if which == Which::Updates || category.is_some_and(|c| c != "Game" && c != "Games") {
        return;
    }
    let query = query.to_lowercase();
    let installed = installations();
    for p in presets(HOST) {
        let have = installed.iter().any(|(id, _)| id == p.id);
        if which == Which::Installed && !have {
            continue;
        }
        if !(p.name.to_lowercase() + " uflinux bridge games compatibility").contains(query.trim()) {
            continue;
        }
        if let Some(row) = rows.iter_mut().find(|r| r.id == p.component) {
            if have {
                row.badge = Some(mark("Installed"));
            }
            continue;
        }
        // Keep a single result when the catalogue already has a Steam page.
        if p.id == STEAM.id && steam_in_catalog && query.is_empty() && which == Which::Explore {
            continue;
        }
        rows.insert(
            0,
            RowData {
                id: format!("bridge:{}", p.id),
                title: tr(p.name),
                subtitle: tr("UFlinux Bridge · Debian x86_64"),
                badge: have.then_some(mark("Installed")),
                icon: IconSpec::IconName("applications-games-symbolic".into()),
                download_size: 0,
            },
        );
        *total += 1;
    }
}
pub(super) fn alternative(store: &Store, slot: &gtk::Box, component: &str) {
    while let Some(w) = slot.first_child() {
        slot.remove(&w);
    }
    let Some(p) = presets(HOST).iter().find(|p| p.component == component) else {
        return;
    };
    let b = gtk::Button::with_label(&tr("Manage with UFlinux Bridge"));
    let weak = store.weak.clone();
    b.connect_clicked(move |_| {
        if let Some(store) = weak.upgrade() {
            details(&store, p.id);
        }
    });
    slot.append(&b);
}
pub(super) fn details(store: &Store, id: &str) {
    let Some(p) = presets(HOST).iter().find(|p| p.id == id) else {
        return;
    };
    let weak = store.weak.clone();
    glib::spawn_future_local(async move {
        let installed = gio::spawn_blocking(installations)
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|(key, _)| key == p.id)
            .map(|(_, c)| c);
        let Some(store) = weak.upgrade() else { return };
        let dialog = adw::AlertDialog::new(
            Some(&tr(p.name)),
            Some(&tr(
                "UFlinux Bridge runs this launcher in a dedicated Debian x86_64 container. Emulation may be experimental on your hardware.",
            )),
        );
        dialog.add_response("cancel", &tr("Cancel"));
        if installed.is_some() {
            dialog.add_response("manage", &tr("Manage"));
            dialog.add_response("open", &tr("Open"));
        } else {
            dialog.add_response("install", &tr("Set Up with Bridge"));
        }
        let weak = store.weak.clone();
        dialog.connect_response(None, move |_, response| {
            let Some(store) = weak.upgrade() else { return };
            match response {
                "install" => store.bridge_request(vec!["--preset".into(), p.id.into()]),
                "manage" | "open" => {
                    if let Some(c) = &installed {
                        let result = if response == "open" {
                            Command::new(CTL).args(["launch", c]).spawn()
                        } else {
                            Command::new(BRIDGE).args(["--manage", c]).spawn()
                        };
                        if let Err(e) = result {
                            store.toast(&e.to_string());
                        }
                    }
                }
                _ => (),
            }
        });
        dialog.present(Some(store.window()));
    });
}
const ADVISOR: &str = "/usr/bin/uflinux-bridge-advisor";
impl Store {
    pub(super) fn review_windows(self: &std::rc::Rc<Self>, path: PathBuf, advised: bool) {
        if advised || !std::path::Path::new(ADVISOR).is_file() {
            self.bridge_request(vec!["--open-windows".into(), path]);
            return;
        }
        let weak = self.weak.clone();
        glib::spawn_future_local(async move {
            let file = path.clone();
            let status = gio::spawn_blocking(move || {
                Command::new(ADVISOR).arg("--from-store").arg(file).status()
            })
            .await;
            let Some(store) = weak.upgrade() else { return };
            match status {
                Ok(Ok(s)) if s.code() == Some(20) => {
                    store.bridge_request(vec!["--open-windows".into(), path]);
                }
                Ok(Ok(s)) if s.success() => store.file_review_finished(),
                _ => {
                    store.toast(&tr("App Advisor could not review this file."));
                    store.file_review_finished();
                }
            }
        });
    }

    pub(super) fn bridge_request(&self, args: Vec<PathBuf>) {
        let weak = self.weak.clone();
        let file = args
            .first()
            .is_some_and(|s| s.as_os_str() == "--open-windows");
        let done = move |store: &Store| {
            if file && let Some(s) = store.weak.upgrade() {
                s.file_review_finished();
            }
        };
        let launch = move |store: &Store| {
            if let Err(e) = Command::new(BRIDGE).args(&args).spawn() {
                store.toast(&e.to_string());
            }
            done(store);
        };
        if std::path::Path::new(BRIDGE).is_file() {
            launch(self);
            return;
        }
        let dialog = adw::AlertDialog::new(
            Some(&tr("Install UFlinux Bridge?")),
            Some(&tr(
                "After installation, Bridge will open a setup wizard. You can review permissions before running the program.",
            )),
        );
        dialog.add_response("cancel", &tr("Cancel"));
        dialog.add_response("install", &tr("Install"));
        dialog.set_close_response("cancel");
        dialog.connect_response(None, move |_, response| {
            let Some(store) = weak.upgrade() else { return };
            if response != "install" {
                done(&store);
                return;
            }
            if store.jobs.busy() {
                store.toast(&tr("Another change is still running."));
                done(&store);
                return;
            }
            let system = store.system.borrow().clone();
            let weak = weak.clone();
            let launch = launch.clone();
            store.jobs.run(
                mark("Installing UFlinux Bridge"),
                move |_| {
                    helper_said(system.call(&Call::InstallOfficial {
                        package: "uflinux-bridge".into(),
                        source_key: "apk:uflinux".into(),
                    }))
                },
                move |ok, words| {
                    if let Some(store) = weak.upgrade() {
                        if ok {
                            launch(&store);
                            store.refresh_now();
                        } else {
                            store.toast(&words);
                            done(&store);
                        }
                    }
                },
            );
            store.jobs.track_system();
        });
        dialog.present(Some(self.window()));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_bridge_steam_on_x86() {
        assert_eq!(presets("x86_64").len(), 1);
        assert_eq!(presets("x86_64")[0].id, "epic-games");
        for host in ["aarch64", "riscv64", "ppc64le"] {
            assert_eq!(presets(host).len(), 2);
        }
        assert!(presets("unknown").is_empty());
    }
    #[test]
    fn updates_never_include_presets() {
        let mut rows = vec![];
        let mut total = 0;
        include(&mut rows, &mut total, Which::Updates, "", None, false);
        assert_eq!(total, 0);
        include(&mut rows, &mut total, Which::Explore, "epic", None, false);
        assert_eq!(total, 1);
        assert_eq!(rows[0].id, "bridge:epic-games");
    }
}
