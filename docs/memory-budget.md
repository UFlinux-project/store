# What the software centre costs

The numbers below are measured, not estimated, on the development machine, from a
release build with the profile the APKBUILD uses (`opt-level = "s"`, fat LTO, eight
codegen units). The two fixtures are real Alpine 3.24 indexes for `x86_64`:

| fixture | file | records |
|---|---|---|
| `main` | 528,757 B | 5,964 |
| `community` | 2,520,889 B | 22,710 |
| both | 3,049,646 B | 28,674 records, 28,663 entries |

Two full Alpine repositories - what an installed desktop will actually have - produce a
catalogue of 8.3 MB and a search index of 4.1 MB, 16 MB of cache directory in total.

## A refresh

`cargo run --release -p ufstore-search --example scale -- <path>/APKINDEX.tar.gz`
prints this table for one repository, with the process's live and peak resident set
beside each phase. The `community` fixture:

| phase | time | live RSS after |
|---|---|---|
| read and parse the index | 143 ms | 42 MiB |
| scan metainfo and desktop files | 0.1 ms | 42 MiB |
| merge into catalog entries | 116 ms | 94 MiB |
| write `catalog.bin` | 139 ms | 94 MiB |
| build the search index from the file | 440 ms | 114 MiB |
| open both, as the interface would | 27 ms | 115 MiB |

The whole helper, both repositories, from an empty cache:

| run | time | peak RSS |
|---|---|---|
| cold, 3.0 MB downloaded | 1.96 s | 134 MiB |
| repeat, both indexes answered `304` | 1.34 s | 134 MiB |
| `--offline`, rebuild from the cached copies | 1.18 s | 134 MiB |
| `status`, no network and no writing | 0.066 s | 8 MiB |

The repeat costs almost as much as the cold run because almost none of it is the
network: two conditional GETs are answered in about a hundred milliseconds, and the rest
is re-parsing two indexes and rebuilding both caches. That is the price of replacing the
index rather than patching it, and it is paid by a background process for two seconds.

## A keystroke

Warm searches against the `community` fixture, 22,699 documents, twenty results:

| typed | time | hits |
|---|---|---|
| `calc` | 398 µs | 20 |
| `text editor` | 470 µs | 20 |
| `lib` | 238 µs | 20 |
| `firefox` | 153 µs | 17 |
| `mp3` | 126 µs | 15 |
| `z` | 79 µs | 8 |

Against `main` alone the same queries take 21 to 147 µs. The slowest search on a
two-repository system is about a fortieth of a 20 ms frame, which is why the search runs
on a worker thread for honesty rather than for necessity, and why the debounce is there
to keep the list from being rebuilt forty times for four keystrokes.

Opening both caches - what the window does at start-up, 8.3 MB of catalogue plus a
four-megabyte index - takes 27 ms.

## The budgets

| program | budget | measured | what the budget is made of |
|---|---|---|---|
| `uflinux-software` | 80 MiB | - | 8.3 MB of catalogue read once, the index as mappings, GTK and libadwaita, sixty rows |
| `uflinux-software-refresh` | 192 MiB | 134 MiB | one index's parsed records, every catalog entry, Tantivy's writer |
| `uflinux-software-system` | 15 MiB | - | one request, one child process, one JSON reply |
| the cache on disk | 20 MiB | 16 MiB | two repositories' indexes, catalogue and index |

The refresh's budget is loose on purpose. It runs for two seconds, at login or on a
timer, and the alternative - holding less by doing more work per byte - is the list
below. The interface's budget is the tight one, because it is the one that competes with
the applications a person is actually using.

## What was not optimised, and what that costs

- **One index's records are all in memory at once**: 42 MiB for `community`. Parsing
  into the builder record by record, and dropping each one, would take about a third off
  the peak. It was not done because `ApkIndex` is much easier to reason about as a
  collection of whole records, the refresh is a short-lived process, and the peak is
  bounded by the repository rather than by how long the store has been open.
- **Every catalog entry is in memory at once**: 50 MiB for 22,700 of them, most of it
  the strings and the five vectors each entry owns. Writing the catalogue while merging,
  rather than after, would stream this away, at the cost of not being able to sort the
  entries - and the order is the point of the catalogue.
- **Tantivy's writer will not open below about 15 MiB of arena**, so no arrangement of
  this code puts the refresh's budget under about 60 MiB.
- **The index is rebuilt whole**: 440 ms and 4.1 MB, every time, rather than a diff. A
  diff would be faster on a machine that already has an index, and wrong forever the
  first time it disagrees with the catalogue about which row an entry is on.
- **The catalogue is read into memory rather than mapped.** `mmap` would save the copy
  and cost the interface a file it must not truncate while reading it; the refresh writes
  a temporary file and renames it, so the window can hold the old bytes as long as it
  likes either way, and 8.3 MB was judged cheaper than the reasoning.

## How to measure it again

```bash
cargo build --release -p uflinux-software-refresh -p ufstore-search
cargo run --release -p ufstore-search --example scale -- \
    "${XDG_CACHE_HOME:-$HOME/.cache}"/uflinux/software/sources/apk_main-*/APKINDEX.tar.gz
UFLINUX_SOFTWARE_ETC_DIR=/etc /usr/bin/time -v target/release/uflinux-software-refresh refresh
```

The example prints the phase table; `time -v`'s `Maximum resident set size` is the
number the budget table is kept honest against.
