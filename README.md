# UFlinux Store

The software centre for [UFLinux](https://github.com/UFlinux-project/uflinux):
GTK4 on libadwaita, written in Rust. It shows one list of what can be put on this
machine, whatever repository it comes from — the apk repositories in
`/etc/apk/repositories` and the flatpak remotes configured on it — and it
installs, removes and updates from that list.

**Store** opens on Discover with featured apps, categories and a searchable
All Apps grid. Enable **Show Packages** in the three-dot menu to include system tools
and libraries in All Apps and search. **Manage** has its own sidebar for
installed software, updates, repositories and preferences.
Search stays at the top of the sidebar and remembers each section's query.
When the sidebar collapses, search moves below the window header. The
Store / Manage switch moves to the bottom on small screens.

An app offered by Alpine and Flatpak has one page when its component IDs
match or the shipped alias table links them. Select a source or installed
copy on that page to act on it. The initial selection favours installed
copies, then saved choices, then the configured source order. The Tasks
button shows a pie for known progress and a spinner while the total is unknown.

## Three programs

```text
uflinux-software           the window                user, GTK
uflinux-software-refresh   the catalogue builder     user, no GTK, no root
uflinux-software-system    the thing that changes    root, D-Bus, exits when idle
                           the machine
```

They are three because they are afraid of different things. The window must start
fast and hold little; the builder must run at login, before any window exists,
and be killable without taking a window down; the helper runs as root, so it holds
no state, accepts a fixed set of typed operations, and goes away after 45 seconds
of doing nothing. The alternative — one setuid-root program — puts the XML parser,
the HTTP client and the whole toolkit in front of root, and any mistake in any of
them becomes a root mistake. [architecture.md](docs/architecture.md) is the
longer argument.

## Background checks

The UFlinux desktop runs `uflinux-software-refresh refresh --login` once the
panel is visible and the network is ready. This honors the Store preference,
skips a busy cache, and reuses a successful login refresh for six hours while
the catalog exists. Manual Refresh remains available. Other desktops can use
the same login check through XDG autostart.

## What it does today

- Search over the configured apk repositories and flatpak remotes, with results
  while you type, served from an index built by the refresh helper rather than by
  a request per keystroke.
- Install, remove and update. apk work runs the `apk` binary; flatpak work goes
  through libflatpak's transaction, because resolving an application's runtimes
  and extensions is the part that is genuinely hard to get right.
- An updates page: what has a newer version, from which source, and how big it is
  before anything is downloaded.
- A source choice per application, stored against the component id, and an ordered
  list of sources for everything else.
- System tools and libraries kept out of the way by default, with a rule for the
  decision that the interface can show.

Categories and screenshots depend on the metadata available for each app.
An Alpine package can use the artwork and description of its matching Flatpak.
After updating the alias table, refresh the catalogue to regroup installed
software and rebuild the search index.

## The crates

| Crate | What it is for | GLib |
|---|---|---|
| `ufstore-core` | apk versions, source identity, preferences, paths, cancellation, atomic writes | no |
| `ufstore-http` | conditional GET, a small thread pool, the download state file | no |
| `ufstore-apk` | `APKINDEX`, `/lib/apk/db`, `/etc/apk/repositories`, metainfo and `.desktop` scanning, the classifier | no |
| `ufstore-catalog` | `AppEntry`, the binary catalogue format, the builder, the package-to-component aliases | no |
| `ufstore-search` | the Tantivy schema, the query builder, the searcher | no |
| `ufstore-index` | the refresh itself: fetch, parse, build, write both caches | no |
| `ufstore-flatpak` | remotes, the downloaded AppStream catalogue, installed refs, transactions | yes |
| `uflinux-software` | the GTK4 window | yes |
| `uflinux-software-refresh` | the catalogue builder: the CLI, the summary it prints, the status file the window reads | no |
| `uflinux-software-system` | the root helper on the system bus | yes |

`default-members` in the workspace manifest lists the GLib-free crates plus the
refresh helper, so `cargo test` runs the whole suite that is not about widgets on
a machine with no GTK headers installed.

## Opening apps and packages

The web store uses `appstream://COMPONENT` links to open an app overview for
review. UFLinux desktop defaults select Store as the AppStream handler.
To review a local `.apk`, `.flatpakref`, `.flatpak`, or Type 2 `.AppImage`,
choose **Install from File…** in the three-dot menu in Store or Manage. You
can also drop the file onto Applications in UFLinux Files or pass its path
to `uflinux-software`.

Alpine packages use the system installation. A local APK with an unverified
signature needs separate confirmation and fresh administrator authorization.
In that case apk resolves dependencies from the installed system. Flatpak
references and bundles use the scope selected in Store and show any
repositories the installation may add. AppImages are installed for the
current user and can be opened or removed from **Manage → Installed**.

## Building and testing

The GUI uses libadwaita 1.9 and GTK 4.18 or later. The workspace needs the toolchain `rust-toolchain.toml` names — 1.100, which is
what Alpine 3.25 ships as `rust`. On a development host that is the rustup
install rather than whatever `cargo` happens to be on `PATH`:

```sh
RUSTUP_TOOLCHAIN=stable ~/.cargo/bin/cargo test                  # default members
RUSTUP_TOOLCHAIN=stable ~/.cargo/bin/cargo test --workspace       # needs GTK headers
RUSTUP_TOOLCHAIN=stable ~/.cargo/bin/cargo build --release --workspace
```

`--workspace` adds `ufstore-flatpak` and the two GLib binaries, which pkg-config
`gtk4`, `libadwaita-1`, `glib-2.0`, `gio-2.0` and `flatpak`, and link OpenSSL
because the HTTP client uses the platform TLS stack. On Alpine those are
`gtk4.0-dev`, `libadwaita-dev`, `glib-dev`, `flatpak-dev` and `openssl-dev`. The
recipe the apps repository builds is `aports/apps/uflinux-software/APKBUILD` in
[UFlinux-project/apps](https://github.com/UFlinux-project/apps), and it is the
reference for what a build needs.

## Moving a path somewhere else

Every directory the store reads or writes has an override, because the tests that
look at `/etc/apk` or `/var/lib/flatpak` have to point them at a fixture tree.
The three that matter outside a test:

| Variable | What it moves |
|---|---|
| `UFLINUX_SOFTWARE_ETC_DIR` | the root `/etc` is read from, and with it `/etc/apk/repositories` |
| `UFLINUX_SOFTWARE_ARCH` | the architecture whose index is fetched, for a chroot or a container whose kernel is not the architecture that matters |
| `UFLINUX_SOFTWARE_REFRESH_HELPER` | the path of the refresh helper the window starts, so a build tree can run its own binary |

`UFLINUX_SOFTWARE_CACHE_DIR`, `UFLINUX_SOFTWARE_CONFIG_DIR` and
`UFLINUX_SOFTWARE_VAR_DIR` are the same idea for the other three roots;
[`paths.rs`](crates/ufstore-core/src/paths.rs) is the list.

## What it costs

Three budgets, one per program, and each one is the reason that program is
separate:

| Program | Budget | Measured | Why that number |
|---|---|---|---|
| `uflinux-software` | 80 MiB | 128.5 MiB under Xvfb | GTK window, catalogue buffer, search index and artwork |
| `uflinux-software-refresh` | 192 MiB | 105–174 MiB offline | one index's parsed records, every catalog entry, Tantivy's writer |
| `uflinux-software-system` | 15 MiB | — | one request, one child process, one JSON reply |
| the cache on disk | 20 MiB | 16 MiB | two repositories' indexes, the catalogue and the index |

The [desktop measurements](docs/memory-budget.md#store-and-manage-release-measurements) use Alpine 3.25.

Earlier release measurements used two real Alpine 3.24 indexes — `main` and
`community`, 28,674 records, 28,663 entries:

```text
refresh, cold              1.96 s        134 MiB peak
refresh, nothing changed   1.34 s        both indexes answered 304 and both caches rebuilt anyway
status                     0.066 s       8 MiB, nothing downloaded
catalogue                  8.3 MB        catalog.bin
search index               4.1 MB
open both, as the window   27 ms         read-only mappings, not a load step
a search as you type       79–470 µs     against 22,699 documents
```

The numbers are the reason for the shape: two seconds of CPU and 134 MiB, in a
process that then exits, is why the design is "download, parse, write, exit"
rather than a resident daemon, and why a refresh can run at login on a machine
that will never open the store. [memory-budget.md](docs/memory-budget.md) is the
same table per phase, with what each phase costs and what was not optimised.

## Layout

```text
crates/           the ten crates above; each crate's tests sit beside it, and the
                  real Alpine index fixtures sit in
                  crates/ufstore-apk/tests/fixtures
data/             desktop entry, icon, metainfo, polkit policy and rules,
                  D-Bus service and bus policy, user units, aliases.json
docs/             architecture.md, memory-budget.md, search.md
```

Tests that would read `/etc/apk` or a metainfo directory point those roots at a
scratch directory through the environment overrides below rather than at a
checked-in fixture tree.

## License

GPL-3.0-only. See `LICENSE`.

## Windows application suggestions

Files and the desktop MIME handler open UFlinux App Advisor. It calls `/usr/libexec/uflinux-software-refresh resolve ID…` for a JSON array of matching apps in the local catalog. Each record contains the canonical ID, display name, installation status and desktop launcher. Missing or unreadable catalogs return an empty array. No refresh runs and the resolver receives only app IDs.

Advisor opens a page with `--show ID`, a supported launcher with `--bridge-preset SLUG` or the Windows setup prompt with `--bridge-open PATH`. The last form avoids a second recommendation. For files opened directly in Store, Advisor runs with `--from-store` and returns status 20 to request Windows compatibility. Store keeps the selected path in its user session. Only the official Bridge package identifier and source go to the privileged installation service.
