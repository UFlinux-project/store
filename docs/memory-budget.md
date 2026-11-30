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

## A list that grows

The list is a page of 120 rows, and *Show more* adds another 120 without moving the rows
already on screen. Every one of those rows is a real widget tree - a row, two labels, a
picture - so the size of the list is the interface's one variable, and the only one that a
person controls by clicking: the whole browse list of a two-repository machine is 28,663
rows, and a search that matches 6,120 of them is 51 presses away.

Nothing about the window has a measured number, because nothing about the window can be
measured here: there is no display and no `Xvfb` on the machine these figures were taken
on, which is why the budget table's measured column for `uflinux-software` is empty
rather than optimistic. The first measurement to take, on a machine with a screen, is
resident set at one page and then at the deepest list *Show more* reaches, with the
catalogue and index already open so the comparison is only the rows. If a deep list
breaks the budget the answer is not a smaller page — it is a `GtkListView` with a
factory, which recycles row widgets instead of accumulating them, and which is the
structure that makes a deep list cheap rather than merely reachable.

What is bounded whatever that measurement says: a deeper answer begins with the shallower
one, so the strings for rows already on screen are re-sent across the queue and then
dropped, not copied into a second widget tree, and the worker's candidate list is one
sorted vector per question rather than one per page.

## The budgets

| program | budget | measured | what the budget is made of |
|---|---|---|---|
| `uflinux-software` | 80 MiB | not measurable here | 8.3 MB of catalogue read once, the index as mappings, GTK and libadwaita, a page of 120 rows and one more page per *Show more* |
| `uflinux-software-refresh` | 192 MiB | 139 MiB cold, 134 MiB warm | one index's parsed records, every catalog entry, Tantivy's writer |
| `uflinux-software-system` | 15 MiB | - | one request, one child process, one JSON reply |
| the cache on disk | 20 MiB | 16 MiB | two repositories' indexes, catalogue and index |

The refresh's budget is loose on purpose. It runs for two seconds, at login or on a
timer, and the alternative - holding less by doing more work per byte - is the list
below. The interface's budget is the tight one, because it is the one that competes with
the applications a person is actually using.

## What a download costs, and kTLS

Memory is not the only scarce thing on the machines this ships to. Decrypting a TLS
record in this process costs a copy and an AES round per block, on the same four modest
cores that are trying to draw the list. kTLS is the kernel's TLS: after the handshake the
record keys go to the socket with `setsockopt(TLS_TX)`/`setsockopt(TLS_RX)` and the body
arrives as plaintext, so the crypto is not this process's work at all.

Measured on a desktop x86-64 with AES-NI - a machine with no trouble of this kind, so the
proportions are what matter, not the absolutes. Process CPU (`CLOCK_PROCESS_CPUTIME_ID`)
for one download over `dl-cdn.alpinelinux.org`, `SSL_OP_ENABLE_KTLS` set either way:

| download | userspace records | kernel records |
|---|---|---|
| a 3 KB icon | 2 ms | 2 ms |
| the 529 KB `main` index | 5 ms | 4 ms |
| the 2.5 MB `community` index | 12-17 ms | 8-9 ms |
| the 11.4 MB Flathub `appstream.xml.gz` | 65-77 ms | 37-38 ms |

About 40 % of the per-byte cost of a download, from the point where the body is bigger
than the handshake. A whole refresh of `main` and `community` takes 1.3 s either way,
because three megabytes of crypto is nine milliseconds and the rest of the second is
parsing 28,663 records and writing a Tantivy index; the saving shows up as a lower
battery drain rather than a faster refresh, and on a board without AES in the silicon, as
a bigger share of a much smaller machine.

Two things had to be true for any of this to happen, and neither is obvious:

- **OpenSSL needs a socket BIO.** It asks its BIO for a descriptor before it will offload,
  and the `openssl` crate's `SslStream` puts a memory BIO over a Rust stream - its own
  `BIO_METHOD`, whose ctrl answers flush and MTU queries and nothing else - so
  `BIO_get_fd` fails and the offload is quietly never attempted. That is why
  `crates/ufstore-http/src/socket.rs` opens the TCP socket itself and hands the descriptor
  to libssl with `SSL_set_rfd`/`SSL_set_wfd`, rather than using `SslStream` over `ureq`'s
  transport. Through `SslStream`, with the option set, `/proc/net/tls_stat` does not move.
- **`ureq` cannot set the option.** Its native-tls backend builds its own context from a
  `TlsConfig` whose knobs are the provider, the roots, SNI and verification. Hence a
  context of ours in `src/tls.rs`, and `ureq` kept for what it is good at: the parser,
  conditional GETs, gzip, and the pool.

The claim is checkable rather than trusted. A refresh ends with `2 TLS connections, 2 with
the kernel doing the records (kTLS in use)`, from the transport's own count, and the
kernel's own `/proc/net/tls_stat` goes up by the same two - `TlsTxSw` and `TlsRxSw`, software
records, since no NIC here does TLS in hardware. With `UFLINUX_SOFTWARE_KTLS=0` the line
reads `0 with the kernel doing the records` and the counters do not move at all, which is
the A/B switch for the table above.

Where kTLS is not there, nothing is worse: `setsockopt` fails, OpenSSL notices, and the
connection carries on with userspace crypto. A kernel built without `CONFIG_TLS`, a
negotiated cipher the kernel does not implement (TLS 1.3 with ChaCha20-Poly1305, for one,
which matters on the ARM machines), and a libssl built without `enable-ktls` all cost the
offload and nothing else. Alpine's OpenSSL is built with it, in 3.21's 3.3.7 and 3.24's
3.5.9 alike.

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
