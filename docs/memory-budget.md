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
| cold, 3.0 MB downloaded | 2.02 s | 136 MiB |
| repeat, both indexes answered `304` | 1.34 s | 136 MiB |
| `--offline`, rebuild from the cached copies | 1.19 s | 130 MiB |
| `status`, no network and no writing | 0.066 s | 8 MiB |

The repeat costs almost as much as the cold run because almost none of it is the
network: two conditional GETs are answered in about sixty milliseconds, and the rest
is re-parsing two indexes and rebuilding both caches. That is the price of replacing the
index rather than patching it, and it is paid by a background process for two seconds.

These are the numbers after the move to `reqwest`, and they are the same numbers as
before it: the client's two runtime threads cost 2 MiB of reserved stack each and nothing
measurable in the peak, because the peak has never been the HTTP part. Re-measure with:

```bash
UFLINUX_SOFTWARE_ETC_DIR=/etc UFLINUX_SOFTWARE_DATA_DIR=/usr/share/uflinux/software \
	./target/release/uflinux-software-refresh refresh --cache=/tmp/ufcache
```

and read `VmHWM` from `/proc/<pid>/status` while it runs; the peak is reached during the
Tantivy pass, not during the download.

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

## Store and Manage release measurements

These are medians of three runs of each locked workspace release build on
Alpine 3.25 x86_64 with GTK 4.24.2 and libadwaita 1.10. Both binaries opened
the same warm Alpine catalogue of 28,636 entries. Xvfb used GTK's X11 backend
and Cairo renderer. Results on a Wayland desktop with a GPU may differ.

| Measurement | Before (3ddaa22) | Store and Manage | Target |
|---|---:|---:|---:|
| First window | 135 ms | 146 ms | 120 ms |
| First matching card | 160 ms | 157 ms | 160 ms |
| Search to first match | 151 ms | 104 ms | 100 ms |
| Idle CPU, one core | 1% | 1% | 1% |
| Resident memory after search | 134.1 MiB | 128.5 MiB | 120 MiB |

AT-SPI polled for the Store window and the VLC label from process launch.
After Ctrl+F, xdotool typed `firefox` with zero delay. Search time includes
typing, the 75 ms debounce and the wait for the `firefox-esr` label. The
measurements include accessibility polling and scheduling overhead. CPU is
the change in process ticks over one idle second. Memory is VmRSS from
`/proc` at the end of that second. With `GDK_DISABLE=gl,vulkan` the new
window used 102.3 MiB. The app leaves rendering choices to GTK.

The first window, search and resident memory missed their targets in this
setup. The long-term desktop budget remains 80 MiB. The UI creates management
and detail pages on first visit, reuses visible cells, and keeps numeric row
positions for paging. Artwork uses four workers, bounded thumbnail caches and
a disk limit. The detail carousel releases large textures when closed.

The refresh helper peaked at 105.3 MiB rebuilding the cached Alpine indexes
with `refresh --offline --no-flatpak`. An offline mixed fixture peaked at
174.2 MiB for 31,829 entries, including 3,457 apps. It used cached Flathub
AppStream metadata, stable refs derived from the metadata, and two simulated
installed Alpine packages. These are single-run Linux high-water marks.
A live Flatpak refresh may have different costs.

## Earlier desktop release measurements

Alpine 3.24.4 under Xvfb, with 28,665 catalogue entries and cold and warm
artwork-cache runs. The first card and search result were detected through
AT-SPI. Idle CPU is measured over one second as a percentage of one core.

| Measurement | Previous desktop | Redesigned desktop |
|---|---:|---:|
| First window | 130–140 ms | 114–115 ms |
| First matching catalogue card | 231–266 ms | 156–157 ms |
| Typed query to matching row | 317–329 ms | 143–147 ms |
| Idle CPU | 100% | 1% |
| Resident memory | 131–136 MiB | 128–133 MiB |
| Proportional set size | 113–117 MiB | 110–113 MiB |

Draining the worker wake-up pipe accounted for the idle CPU change. Browsing
and search deliver results in pages of 120, and GTK recycles the visible
cells as the list grows. The desktop still exceeds the 80 MiB budget in this
setup. Measuring the same workload on UFLinux under its Wayland compositor
would establish how much memory comes from the graphics stack.

## The budgets

| program | budget | measured | what the budget is made of |
|---|---|---|---|
| `uflinux-software` | 80 MiB | 128.5 MiB under Xvfb | catalogue buffer, search index, GTK, libadwaita, artwork and pages of 120 rows |
| `uflinux-software-refresh` | 192 MiB | 136 MiB cold, 136 MiB warm | one index's parsed records, every catalog entry, Tantivy's writer |
| `uflinux-software-system` | 15 MiB | - | one request, one child process, one JSON reply |
| the cache on disk | 20 MiB | 16 MiB | two repositories' indexes, catalogue and index |

The refresh's budget is loose on purpose. It runs for two seconds, at login or on a
timer, and the alternative - holding less by doing more work per byte - is the list
below. The interface's budget is the tight one, because it is the one that competes with
the applications a person is actually using.

## What a download costs, and the kTLS detour

Memory is not the only scarce thing on the machines this ships to. Decrypting a TLS
record in this process costs a copy and an AES round per block, on the same four modest
cores that are trying to draw the list. kTLS is the kernel's TLS: after the handshake the
record keys go to the socket with `setsockopt(TLS_TX)`/`setsockopt(TLS_RX)` and the body
arrives as plaintext, so the crypto is not this process's work at all.

It was implemented, measured, and then removed with the transport it needed. The
measurement stands on its own, so it is kept: process CPU
(`CLOCK_PROCESS_CPUTIME_ID`) for one download over `dl-cdn.alpinelinux.org` on a desktop
x86-64 with AES-NI - a machine with no trouble of this kind, so the proportions are what
matter, not the absolutes - with `SSL_OP_ENABLE_KTLS` set either way:

| download | userspace records | kernel records |
|---|---|---|
| a 3 KB icon | 2 ms | 2 ms |
| the 529 KB `main` index | 5 ms | 4 ms |
| the 2.5 MB `community` index | 12-17 ms | 8-9 ms |
| the 11.4 MB Flathub `appstream.xml.gz` | 65-77 ms | 37-38 ms |

About 40 % of the per-byte cost of a download, from the point where the body is bigger
than the handshake. A whole refresh of `main` and `community` took 1.3 s either way,
because three megabytes of crypto is nine milliseconds and the rest of the second is
parsing 28,663 records and writing a Tantivy index. That sentence is the whole reason the
offload is gone: the saving was real, was never visible in wall time, and showed up only
as a lower battery drain.

**Why it cannot come back without giving something else up.** OpenSSL asks its BIO for a
descriptor before it will offload, and will not offload over a memory BIO. The store now
fetches with `reqwest`, whose native-tls backend hands the connection to
`tokio-native-tls`, which puts a memory BIO pair between hyper and libssl because hyper -
not libssl - owns the socket and the task that drives it. So `BIO_get_fd` has no
descriptor to answer with, `/proc/net/tls_stat` does not move, and the one way to have
both the kernel's records and this client would be to stop using the client's connection
management and write the transport again. That is the trade the next paragraph is about.

**What the effort bought instead.** The same week produced a hand-written HTTP/2 client
for `ureq` - 4,703 lines, a third of it tests, with the frame parser's bounds enforced and
the HPACK and Huffman tables transcribed from the RFC. It did not reach a passing test
run, and the reason it could not have won is structural rather than incidental: ureq's
transport contract is synchronous and gives one transport to exactly one in-flight
request, so several concurrent streams on one connection would have needed a task, and a
task needs an executor, and the crate had no executor by design. Multiplexing was only
ever available by giving up that design. So the executor was bought, the hand-written
parser was deleted, and what it pays for is measurable on the case that repeats:

```text
three conditional checks: 55.29ms together, 89.07ms one after another
```

and on the case that does not, which is worth knowing too: three bulk indexes, 14.4 MB
between them, download no faster as a batch than one after another on two worker threads.
A refresh asks twelve mirrors "changed?" and a page of applications wants a dozen
pictures; those are latency, and latency is what one connection carrying many requests
fixes. A multi-megabyte body is bandwidth, and it is the same bandwidth whichever way the
requests were issued.

Both cases are in the code as a checkable claim rather than a belief:
`cargo test -p ufstore-http --release -- --ignored --nocapture` prints the protocol each
connection negotiated (all three of Alpine's CDN and Flathub negotiate HTTP/2 today), the
bulk figure, and the conditional figure above.

Where kTLS is not there, nothing is worse: a kernel built without `CONFIG_TLS`, a
negotiated cipher the kernel does not implement (TLS 1.3 with ChaCha20-Poly1305, for one,
which matters on the ARM machines), and a libssl built without `enable-ktls` all cost the
offload and nothing else. Alpine's OpenSSL is built with it, in 3.21's 3.3.7 and 3.25's
3.5.10 alike - so the option is still there for whoever next wants to own a socket for
another reason.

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
number the budget table is kept honest against. Run it against a cache with no
`state.json` to measure the cold path, where the indexes really are downloaded, and
again after that to measure the warm one - they differ by about 5 MiB, and the cold one
is the number the budget has to cover.

Whether the kernel did the TLS records is the last line the refresh prints, and the
kernel's own witness is the delta of the two software counters:

```bash
before=$(awk '/^Tls(Tx|Rx)Sw/{s+=$2} END{print s}' /proc/net/tls_stat)
UFLINUX_SOFTWARE_KTLS=1 uflinux-software-refresh refresh
after=$(awk '/^Tls(Tx|Rx)Sw/{s+=$2} END{print s}' /proc/net/tls_stat)
echo "kernel TLS connections this refresh: $((after - before))"
```

`UFLINUX_SOFTWARE_KTLS=0` on the same command is the comparison, and the CPU difference
between the two is what the table in the section above is made of.
