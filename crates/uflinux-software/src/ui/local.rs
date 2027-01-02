use std::fs::File;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use ufstore_apk::local;
use ufstore_core::{Error, Result, Scope};

use super::Store;

enum Package {
    Apk {
        snapshot: tempfile::TempDir,
        trusted: bool,
    },
    FlatpakRef {
        file: File,
        bytes: Vec<u8>,
        runtime_url: Option<String>,
    },
    FlatpakBundle {
        snapshot: tempfile::TempDir,
        runtime_url: Option<String>,
    },
    AppImage(crate::appimage::Review),
}

struct Review {
    name: String,
    component: Option<String>,
    description: String,
    digest: String,
    package: Package,
}

pub fn add_action(store: &Store) {
    let action = gio::SimpleAction::new("install-file", None);
    let weak = store.weak.clone();
    action.connect_activate(move |_, _| {
        let Some(store) = weak.upgrade() else { return };
        let weak = store.weak.clone();
        let dialog = gtk::FileDialog::builder()
            .title(crate::tr("Install from File"))
            .accept_label(crate::tr("Review"))
            .build();
        let packages = gtk::FileFilter::new();
        packages.set_name(Some(&crate::tr("Packages, AppImages and Windows programs")));
        for suffix in ["apk", "flatpakref", "flatpak", "appimage", "exe", "msi"] {
            packages.add_suffix(suffix);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&packages);
        dialog.set_filters(Some(&filters));
        dialog.open_multiple(
            Some(store.window()),
            None::<&gio::Cancellable>,
            move |files| {
                let (Some(store), Ok(files)) = (weak.upgrade(), files) else {
                    return;
                };
                let files: Vec<_> = files
                    .iter::<gio::File>()
                    .filter_map(std::result::Result::ok)
                    .collect();
                store.open_files(&files);
            },
        );
    });
    store.window().add_action(&action);
}

impl Store {
    pub(super) fn open_files(self: &Rc<Self>, files: &[gio::File]) {
        let mut components = Vec::new();
        for file in files {
            let uri = file.uri();
            if uri.starts_with("appstream:") {
                if let Some(id) = crate::cli::component_of(uri.as_str()) {
                    components.push(id);
                } else {
                    self.toast(&crate::tr(
                        "This AppStream link does not identify an application.",
                    ));
                }
            } else {
                self.file_queue
                    .borrow_mut()
                    .push_back((file.clone(), false));
            }
        }
        if let Some((id, also)) = components.split_first() {
            self.open_component(id, false, also);
        }
        self.review_next_file();
    }

    pub(super) fn review_next_file(self: &Rc<Self>) {
        if self.reviewing_file.get() || !self.ready.get() {
            return;
        }
        let (path, advised) = loop {
            let next = self.file_queue.borrow_mut().pop_front();
            let Some((file, advised)) = next else { return };
            if let Some(path) = file.path() {
                break (path, advised);
            }
            self.toast(&crate::tr("Choose a local installation file."));
        };
        if crate::cli::windows_file(&path) {
            self.reviewing_file.set(true);
            self.review_windows(path, advised);
            return;
        }
        let scope = self.prefs.borrow().flatpak_scope;
        self.reviewing_file.set(true);
        let weak = self.weak.clone();
        glib::MainContext::default().spawn_local(async move {
            let review = gio::spawn_blocking(move || inspect(path, scope))
                .await
                .unwrap_or_else(|_| {
                    Err(Error::unsupported(super::mark(
                        "The file inspection worker stopped.",
                    )))
                });
            let Some(store) = weak.upgrade() else { return };
            match review {
                Ok(review) => store.confirm_file(review, scope),
                Err(error) => {
                    let dialog = adw::AlertDialog::new(
                        Some(&crate::tr("File Could Not Be Opened")),
                        Some(&error.message_in(crate::tr)),
                    );
                    dialog.add_response("close", &crate::tr("Close"));
                    dialog.set_close_response("close");
                    let weak = store.weak.clone();
                    dialog.connect_response(None, move |_, _| {
                        if let Some(store) = weak.upgrade() {
                            store.file_review_finished();
                        }
                    });
                    dialog.present(Some(store.window()));
                }
            }
        });
    }

    fn confirm_file(self: &Rc<Self>, review: Review, scope: Scope) {
        let dialog = adw::AlertDialog::new(
            Some(&crate::tr("Install {name}?").replace("{name}", &review.name)),
            Some(&review.description),
        );
        dialog.add_response("cancel", &crate::tr("Cancel"));
        let label = if matches!(&review.package, Package::AppImage(_)) {
            crate::tr("Install for This User")
        } else {
            crate::tr("Install")
        };
        dialog.add_response("install", &label);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("install", adw::ResponseAppearance::Suggested);
        let review = std::cell::RefCell::new(Some(review));
        let weak = self.weak.clone();
        dialog.connect_response(None, move |_, response| {
            let (Some(store), Some(review)) = (weak.upgrade(), review.take()) else {
                return;
            };
            if response != "install" {
                store.file_review_finished();
            } else if matches!(review.package, Package::Apk { trusted: false, .. }) {
                store.confirm_unverified(review, scope);
            } else {
                store.install_reviewed(review, scope);
            }
        });
        dialog.present(Some(self.window()));
    }

    fn confirm_unverified(self: &Rc<Self>, review: Review, scope: Scope) {
        let dialog = adw::AlertDialog::new(
            Some(&crate::tr("Unverified Package")),
            Some(&crate::tr(
                "Alpine could not verify this signature. Installing gives the package system access. Continue only if you trust its origin. Any dependencies must already be installed.",
            )),
        );
        dialog.add_response("cancel", &crate::tr("Cancel"));
        dialog.add_response("override", &crate::tr("Install Unverified Package"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("override", adw::ResponseAppearance::Destructive);
        let review = std::cell::RefCell::new(Some(review));
        let weak = self.weak.clone();
        dialog.connect_response(None, move |_, response| {
            let (Some(store), Some(review)) = (weak.upgrade(), review.take()) else {
                return;
            };
            if response == "override" {
                store.install_reviewed(review, scope);
            } else {
                store.file_review_finished();
            }
        });
        dialog.present(Some(self.window()));
    }

    fn install_reviewed(self: &Rc<Self>, review: Review, scope: Scope) {
        if self.jobs.busy() {
            self.toast(&crate::tr(
                "Another change is running. Try opening the file again when it finishes.",
            ));
            self.file_review_finished();
            return;
        }
        let system = self.system.borrow().clone();
        let weak = self.weak.clone();
        let name = review.name.clone();
        let package = matches!(&review.package, Package::Apk { .. }).then(|| name.clone());
        let component = review.component.clone();
        let package_for_refresh = package.clone();
        let is_appimage = matches!(&review.package, Package::AppImage(_));
        let system_scope = !is_appimage && (package.is_some() || scope == Scope::System);
        self.jobs.run_operation(
            &crate::tr("Installing {name}").replace("{name}", &name),
            review.component.clone(),
            package,
            Some(crate::tr("Installing")),
            move |sink| {
                match review.package {
                    Package::Apk { snapshot, trusted } => {
                        let file = local::open(&snapshot.path().join("package.apk"))?;
                        super::helper_said(system.install_file(
                            &file,
                            "apk",
                            &review.digest,
                            !trusted,
                            None,
                        ))?;
                    }
                    Package::FlatpakRef {
                        bytes, runtime_url, ..
                    } if scope == Scope::User => {
                        super::forward_flatpak(&sink, |progress| {
                            ufstore_flatpak::transaction::install_ref(
                                scope,
                                &bytes,
                                runtime_url,
                                progress,
                            )
                        })?;
                    }
                    Package::FlatpakRef {
                        file, runtime_url, ..
                    } => {
                        super::helper_said(system.install_file(
                            &file,
                            "flatpakref",
                            &review.digest,
                            false,
                            runtime_url,
                        ))?;
                    }
                    Package::FlatpakBundle {
                        snapshot,
                        runtime_url,
                    } => {
                        let path = snapshot.path().join("package.flatpak");
                        if scope == Scope::User {
                            super::forward_flatpak(&sink, |progress| {
                                ufstore_flatpak::transaction::install_bundle(
                                    scope,
                                    &path,
                                    runtime_url,
                                    progress,
                                )
                            })?;
                        } else {
                            let file = local::open(&path)?;
                            super::helper_said(system.install_file(
                                &file,
                                "flatpak",
                                &review.digest,
                                false,
                                runtime_url,
                            ))?;
                        }
                    }
                    Package::AppImage(review) => review.install()?,
                }
                Ok(crate::tr("{name} installed").replace("{name}", &name))
            },
            move |ok, message| {
                let Some(store) = weak.upgrade() else { return };
                store.toast(&message);
                if ok && is_appimage {
                    if let Some(page) = store.installed.get() {
                        page.refresh_appimages();
                    }
                    store.file_review_finished();
                } else if ok {
                    let weak = store.weak.clone();
                    store.jobs.run_operation(
                        &crate::tr("Refreshing installed apps"),
                        component,
                        package_for_refresh,
                        Some(crate::tr("Finishing…")),
                        |_| super::refresh::run_local().map(|_| String::new()),
                        move |updated, message| {
                            let Some(store) = weak.upgrade() else { return };
                            if updated {
                                store.worker.ask(super::Request::Reload);
                                store.reload_pages();
                                let detail = store.detail_id.borrow().clone();
                                if let Some(id) = detail {
                                    store.request_detail(&id);
                                }
                            } else {
                                store.toast(&message);
                            }
                            store.file_review_finished();
                        },
                    );
                } else {
                    store.file_review_finished();
                }
            },
        );
        if system_scope {
            self.jobs.track_system();
        }
    }

    pub(super) fn file_review_finished(self: &Rc<Self>) {
        self.reviewing_file.set(false);
        self.review_next_file();
    }
}

fn review_runtime(
    description: &mut String,
    descriptor: Option<&str>,
    scope: Scope,
) -> Option<String> {
    let descriptor = descriptor?;
    let url = ufstore_http::Fetch::new()
        .get(descriptor, None, 1024 * 1024)
        .ok()
        .filter(|response| response.is_ok())
        .and_then(|response| {
            ufstore_flatpak::transaction::preview_repository(&response.bytes, scope).ok()
        });
    if let Some(url) = &url {
        description.push_str(
            &crate::tr("\n\nThe install may also add this runtime repository:\n{runtime}")
                .replace("{runtime}", url),
        );
    } else {
        description.push_str(
            &crate::tr("\n\nThe runtime repository could not be reviewed:\n{runtime}")
                .replace("{runtime}", descriptor),
        );
    }
    url
}

fn inspect(path: PathBuf, scope: Scope) -> Result<Review> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if extension.eq_ignore_ascii_case("apk") {
        let input = local::open(&path)?;
        let program = local::executable()?;
        let snapshot = tempfile::tempdir().map_err(|error| {
            Error::io(ufstore_core::mark("creating APK review directory"), error)
        })?;
        let target = snapshot.path().join("package.apk");
        let digest = local::stage(&input, &target)?;
        let trusted = local::verification(&program, &target)?;
        let record = local::inspect(&program, &target)?;
        let architecture = record.arch.as_str();
        let current = std::process::Command::new(program)
            .arg("--print-arch")
            .output()
            .map_err(|error| Error::io(ufstore_core::mark("reading Alpine architecture"), error))?;
        if architecture != "noarch"
            && architecture != String::from_utf8_lossy(&current.stdout).trim()
        {
            return Err(Error::unsupported(
                crate::tr("This APK is built for {architecture}.")
                    .replace("{architecture}", &architecture),
            ));
        }
        Ok(Review {
            name: record.name,
            component: None,
            description: crate::tr(
                "Alpine package {version} ({architecture})\nInstall for all users\n\n{summary}",
            )
            .replace("{version}", &record.version)
            .replace("{architecture}", &architecture)
            .replace("{summary}", &record.description),
            digest,
            package: Package::Apk { snapshot, trusted },
        })
    } else if extension.eq_ignore_ascii_case("flatpakref") {
        let file = local::open(&path)?;
        let bytes = local::ref_bytes(&file)?;
        let info = ufstore_flatpak::transaction::preview_ref(&bytes, scope)?;
        // The same two phrases the rows and the repositories page use, and the
        // preposition rather than the noun: a bare "this user" glued into an
        // English word order is the shape a translator cannot decline.
        let location = super::row::scope_label(scope);
        let mut description = crate::tr(
            "Flatpak branch {branch}\nInstall {location}\n\nThe install may add this repository:\n{url}",
        )
        .replace("{branch}", &info.branch)
        .replace("{location}", &location)
        .replace("{url}", &info.url);
        let runtime_url = review_runtime(&mut description, info.runtime_repo.as_deref(), scope);
        Ok(Review {
            component: ufstore_core::ComponentId::new(&info.name).map(|id| id.to_string()),
            name: info.name,
            description,
            digest: local::digest(&bytes),
            package: Package::FlatpakRef {
                file,
                bytes,
                runtime_url,
            },
        })
    } else if extension.eq_ignore_ascii_case("flatpak") {
        let file = local::open(&path)?;
        let snapshot = tempfile::tempdir().map_err(|error| {
            Error::io(
                ufstore_core::mark("creating Flatpak review directory"),
                error,
            )
        })?;
        let target = snapshot.path().join("package.flatpak");
        let digest = local::stage(&file, &target)?;
        let info = ufstore_flatpak::transaction::preview_bundle(&target, scope)?;
        let mut description =
            crate::tr("Flatpak bundle {id}\nBranch {branch} ({architecture})\nInstall {location}")
                .replace("{id}", &info.id)
                .replace("{branch}", &info.branch)
                .replace("{architecture}", &info.arch)
                .replace("{location}", &super::row::scope_label(scope));
        if !info.summary.is_empty() {
            description.push_str(&format!("\n\n{}", info.summary));
        }
        if let Some(origin) = info.origin.as_deref() {
            description.push_str(
                &crate::tr("\n\nThe install may add this repository:\n{url}")
                    .replace("{url}", origin),
            );
        }
        let runtime_url = review_runtime(&mut description, info.runtime_repo.as_deref(), scope);
        Ok(Review {
            name: info.name,
            component: ufstore_core::ComponentId::new(&info.id).map(|id| id.to_string()),
            description,
            digest,
            package: Package::FlatpakBundle {
                snapshot,
                runtime_url,
            },
        })
    } else if extension.eq_ignore_ascii_case("appimage") {
        let review = crate::appimage::inspect(&path)?;
        let mut description =
            crate::tr("AppImage for {architecture} · {size}\nInstall for this user")
                .replace("{architecture}", std::env::consts::ARCH)
                .replace("{size}", &glib::format_size(review.image.size));
        if !review.image.summary.is_empty() {
            description.push_str(&format!("\n\n{}", review.image.summary));
        }
        Ok(Review {
            name: review.image.name.clone(),
            component: None,
            description,
            digest: review.image.id.clone(),
            package: Package::AppImage(review),
        })
    } else {
        Err(Error::unsupported(super::mark(
            "Choose an Alpine package, a Flatpak reference or bundle, or an AppImage.",
        )))
    }
}
