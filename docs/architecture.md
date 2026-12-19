# How the software centre is put together

Three programs, one workspace. The split is the design: each part is sized for the
machine it runs on and the thing it is afraid of.

```text
uflinux-software            the window                 user, GUI
uflinux-software-refresh    the catalogue builder      user, no GUI, no root
uflinux-software-system     the thing that changes     root, D-Bus, idle-exit
                            the machine
```

The interface does not need root to show anything, because everything it shows is in
a cache the refresh helper wrote. The refresh helper does not need root either: it
reads `/etc/apk/repositories`, downloads, and writes only inside
`$XDG_CACHE_HOME/uflinux/software`. Only changing the system needs privilege, and that
is the one place where a process runs as root - so it is as small as it can be, holds
no state, and exits after 45 seconds of doing nothing.

The alternative - one program, setuid root - means the whole GTK interface, its HTML
rendering of descriptions, its XML parsers and its network client run as root, and any
mistake in any of them is a root mistake.

## The crates

| Crate | What it is for | Links GLib |
|---|---|---|
| `ufstore-core` | apk versions, source identity, preferences, paths, cancellation, atomic writes | no |
| `ufstore-http` | fetching with conditional GET, a ceiling on every body, batches over one client, the download state file | no |
| `ufstore-apk` | the apk on-disk reality: `APKINDEX`, `lib/apk/db`, `/etc/apk/repositories`, AppStream metainfo, the three-tier classifier | no |
| `ufstore-catalog` | the compiled catalogue: `AppEntry`, the binary format, the builder, the name-to-component aliases | no |
| `ufstore-search` | the Tantivy schema, the query builder, the searcher | no |
| `ufstore-flatpak` | remotes, the downloaded AppStream catalogue, installed refs, transactions | yes |
| `ufstore-index` | the refresh itself: fetch, parse, build, write | no |

`cargo test` runs only the crates in the first six rows, so a test run needs no
display and no desktop libraries. The GLib crates are built explicitly and are checked
in CI, not tested: their logic is deliberately thin, and the parts that are not
(the remote parser, the catalogue reader, the join into offers) are in modules that
avoid GLib precisely so they can be tested.

## Data flow

```text
/etc/apk/repositories ─┐
                       ├─▶ APKINDEX.tar.gz ─▶ records ─┐
cached copies ─────────┘                               │
                                                       ├─▶ CatalogBuilder ─▶ catalog.bin
/var/lib/apk/db/installed ─▶ installed packages ───────┤                         │
/usr/share/metainfo ───────▶ component metadata ───────┤                         ├─▶ the window
/usr/share/applications ───▶ desktop entries ───────────┤                         │
                                                       │                         └─▶ the search index
flatpak: remotes, refs, ─▶ flatpak offers ──────────────┘
         appstream cache                                     (one row per application,
                                                              one offering per source)
```

`catalog.bin` and `search/` are built from the same `Vec<AppEntry>` in the same order,
which is what makes a search hit usable as a row number rather than as a lookup. It is
also why both are written last, together, and atomically: a window that opens the pair
from before the refresh sees a consistent world, and one that opens the pair after it
sees the new one.

The two halves of the input are unrelated until the builder joins them, so the refresh runs
them at the same time: the apk indexes go out as one batch and are parsed while a thread of
the helper's own scans the flatpak installations, and that thread is joined at the one point
its answers are needed, after every index has been read. The scan syncs every remote, so on
a machine with Flathub it is the slower of the two halves and the only network the flatpak
side ever does; the peak memory is the same either way, because the offers were always held
for the whole run, and what the overlap buys is wall time.

Every byte size a person is shown is formatted by `ufstore_catalog::entry::human_bytes`,
in decimal SI units: a `1 MB` download is a million bytes, the number the web store and
`apk`'s own totals print. Binary multiples are for memory budgets, not for sizes.

## The cache

```text
$XDG_CACHE_HOME/uflinux/software/
    catalog.bin                 the catalogue the window reads
    search/                     the Tantivy index
    state.json                  one record per URL: etag, sha256, times, sizes
    sources/apk-main-2f7c1a9b4d3e/APKINDEX.tar.gz   the last good copy of each index
```

Everything in it is a cache in the strict sense: deleting the directory costs a
download and loses nothing, and a file the store does not recognise is treated as
missing rather than as damage. That is what lets the format change without a migration
and lets a partially written file be ignored rather than panic.

The directory name for a source is a printable prefix of its key plus twelve
hexadecimal digits of its SHA-256, because a repository URL is allowed to contain a
`/` and two sources whose names collide would otherwise share a directory and overwrite
each other's index.

## The refresh contract

`uflinux-software-refresh` is allowed to fail at a single source and is not allowed to
lose data doing it:

- A source that will not answer keeps its previous index, which is still parsed and
  still offered, and appears in the report as `cached`. A repository on a plane is a
  fact about the plane, not a reason to show an empty page.
- A source whose index is byte-identical to the cached copy is not re-downloaded and
  not re-parsed: `ETag` and `If-Modified-Since` ask the question first, and `sha256`
  answers it after.
- Both caches are written only after every index has been parsed successfully into the
  builder, one at a time, so the peak is one index rather than the sum of them.
- Exit status is 0 when every source answered and 1 otherwise, which is what the user
  unit logs; a non-zero status has never made the store show less than it did before.

`--json` prints one object with the same facts, keyed, which is what the repository
page reads.

## Changing the system

The window talks to `uflinux-software-system` over the system bus at
`org.uflinux.Software.System1`, object `/org/uflinux/Software/System`. Requests
and replies carry JSON and the helper emits `Progress` and `Done` signals.
`InstallFile` also carries a Unix file descriptor and verifies the digest of
the reviewed file. APKs are staged in a private helper-owned directory.
A separate polkit action authorizes packages with an unverified signature.
That apk invocation reads the installed set with repository and cache access
disabled.

`Refresh` and `Status` need no authorisation because they
change nothing - the helper runs the refresh helper as the calling user, not as root,
and drops its privileges to do it.

apk work runs the `apk` binary rather than reimplementing solver and I/O; flatpak work
goes through libflatpak's transaction, because resolving an application's runtimes and
extensions is the part that is genuinely hard to get right and the same code either
way.

## Sources and priority

A source is one apk repository or one flatpak remote, and the store keeps them in one
ordered list rather than in two groups, because a person editing the order is thinking
about one list: Firefox can come from the apps repository, from Alpine's `community`,
from Flathub or from FlatPark, and the answer to "which one do I get" is a position.

The default order is UFLinux's apps repository, the distro's own repository, Alpine's
`main` and `community`, Flathub, FlatPark, and then anything else - apk repositories
ahead of flatpak remotes, so adding a third-party source never silently outranks the
distro's own.

The catalogue groups applications by normalized component ID. Curated apk
aliases bridge different package names and short launchers. Similar display
names alone never establish identity. Metadata fallback works per field,
so an Alpine name and a Flatpak screenshot can coexist on the same entry.

The detail page favours installed copies, then the saved choice and global
order. A saved choice records the source key, package or Flatpak ref, and
scope. Older preferences with only a source key remain valid. Multiple apk
repositories can offer the same installed package. The installed copies list
shows it once and keeps Flatpak branches and user or system installs separate.
Opening a page from Updates selects a copy with a pending update.
