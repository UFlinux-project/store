//! The record of what was fetched when, so the next run can ask "changed?".
//!
//! One JSON file, `state.json` in the cache directory, keyed by the URL that was
//! requested. It holds validators (`ETag`, `Last-Modified`) and a little
//! bookkeeping (when, how big, what checksum) so the repository page can say
//! "checked 12 minutes ago" without contacting anything, and so a refresh that
//! changed nothing can be reported as such.
//!
//! It is deliberately not a database and deliberately not part of `catalog.bin`:
//! the catalog is written by one run and mapped by another, while this file is
//! read and written by whoever is fetching. Keeping them apart means a failed
//! fetch updates the validators and nothing else.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::Serialize;

use ufstore_core::Result;
use ufstore_core::atomic;
use ufstore_core::paths;

/// What we know about one URL after a successful fetch.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FetchRecord {
    /// `ETag` as the server sent it, quotes included: it has to go back unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// Seconds since the epoch of the last successful fetch, conditional or not.
    #[serde(default)]
    pub fetched_unix: i64,
    /// Seconds since the epoch of the last fetch that actually transferred bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_unix: Option<i64>,
    /// Size of the body as transferred, before decompression.
    #[serde(default)]
    pub bytes: u64,
    /// SHA-256 of the decompressed body, hex. Lets a run skip re-parsing an index
    /// that arrived byte-identical even when the server had no validator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl FetchRecord {
    pub fn is_stale(&self, max_age: std::time::Duration, now: i64) -> bool {
        let age = now.saturating_sub(self.fetched_unix).max(0) as u64;
        age >= max_age.as_secs()
    }
}

/// The whole file. A map rather than a list, because the only operation on it is
/// "look this URL up", and `BTreeMap` keeps the file diffable when someone opens
/// it in an editor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FetchState {
    #[serde(default)]
    entries: BTreeMap<String, FetchRecord>,
}

impl FetchState {
    pub fn path() -> std::path::PathBuf {
        paths::state_path()
    }

    /// Reads the file. A missing or broken file is an empty state rather than an
    /// error: the cost of losing it is one full re-download, not a failure.
    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        atomic::read_json(path).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        atomic::write_json(path, self)
    }

    pub fn get(&self, url: &str) -> Option<&FetchRecord> {
        self.entries.get(url)
    }

    pub fn insert(&mut self, url: &str, record: FetchRecord) {
        self.entries.insert(url.to_string(), record);
    }

    /// Drops the validators for `url`, so the next request is unconditional. Used
    /// when a repository is edited or removed and when a conditional request is
    /// answered with something we cannot use.
    pub fn invalidate(&mut self, url: &str) -> bool {
        self.entries.remove(url).is_some()
    }

    pub fn retain_urls(&mut self, keep: impl Fn(&str) -> bool) {
        self.entries.retain(|url, _| keep(url));
    }

    pub fn urls(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Builds a record for a fetch that transferred `bytes`, keeping validators
    /// from the response. The URL is the caller's key, not part of the record.
    pub fn record_for(
        etag: Option<&str>,
        last_modified: Option<&str>,
        bytes: u64,
        sha256: Option<String>,
    ) -> FetchRecord {
        let now = now_unix();
        FetchRecord {
            etag: etag.map(str::to_string),
            last_modified: last_modified.map(str::to_string),
            fetched_unix: now,
            changed_unix: Some(now),
            bytes,
            sha256,
        }
    }

    /// Merges another state into this one, newest fetch winning. Two runs can
    /// write this file - the refresh helper and the store itself - and the last
    /// writer must not erase a repository the other one just checked.
    pub fn merge(&mut self, other: &Self) {
        for (url, incoming) in &other.entries {
            match self.entries.get_mut(url) {
                Some(existing) if existing.fetched_unix >= incoming.fetched_unix => {}
                _ => {
                    self.entries.insert(url.clone(), incoming.clone());
                }
            }
        }
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or_default()
}

/// SHA-256 of a body, hex, without pulling in a crypto crate: the digest is only
/// a change detector, so it is computed by the small implementation below rather
/// than by linking OpenSSL a second time.
pub fn sha256_hex(bytes: &[u8]) -> String {
    digest::sha256_hex(bytes)
}

#[allow(clippy::unreadable_literal, clippy::many_single_char_names)]
mod digest {
    //! SHA-256, the FIPS 180-4 formulation, in about eighty lines.
    //!
    //! A crate would be smaller to write but not smaller to ship: this hash is
    //! only used to notice that an index changed, and the store already links
    //! OpenSSL through TLS rather than through a hash dependency of its own.
    //!
    //! `unreadable_literal` is allowed for the whole module: the round constants
    //! and the initial state are written exactly as FIPS 180-4 writes them, and
    //! `0x428a_2f98` is a constant nobody can check against the standard. The
    //! eight round variables are `a` to `h` for the same reason.

    use std::fmt::Write as _;

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    pub fn sha256_hex(bytes: &[u8]) -> String {
        let mut state = [
            0x6a09e667u32,
            0xbb67ae85,
            0x3c6ef372,
            0xa54ff53a,
            0x510e527f,
            0x9b05688c,
            0x1f83d9ab,
            0x5be0cd19,
        ];
        let bit_len = (bytes.len() as u64).wrapping_mul(8);

        for chunk in bytes.chunks(64) {
            let mut block = [0u8; 64];
            block[..chunk.len()].copy_from_slice(chunk);
            if chunk.len() == 64 {
                compress(&mut state, &block);
            } else {
                // Padding belongs to the final block only; the caller's length is
                // appended after a single 1 bit and enough zeroes.
                block[chunk.len()] = 0x80;
                if chunk.len() >= 56 {
                    compress(&mut state, &block);
                    block = [0u8; 64];
                }
                block[56..].copy_from_slice(&bit_len.to_be_bytes());
                compress(&mut state, &block);
                return hex(&state);
            }
        }

        // Input length was a multiple of 64 (including zero): emit one padded block.
        let mut block = [0u8; 64];
        block[0] = 0x80;
        block[56..].copy_from_slice(&bit_len.to_be_bytes());
        compress(&mut state, &block);
        hex(&state)
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (word, slot) in block.as_chunks::<4>().0.iter().zip(w[..16].iter_mut()) {
            *slot = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }

    fn hex(state: &[u32; 8]) -> String {
        let mut out = String::with_capacity(64);
        for word in state {
            // `write!` rather than `push_str(&format!(..))`: the string is already
            // there and the capacity is already reserved.
            let _ = write!(out, "{word:08x}");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("ufstore-state-test").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("state.json")
    }

    #[test]
    fn sha256_matches_the_known_vectors() {
        // Vectors computed with Python's hashlib against the same inputs, chosen
        // to sit on both sides of the padding rule: the empty message, one short
        // message, 55 and 56 bytes (the last block gains the length or does not),
        // exactly one block, one block plus a byte, and a long multi-block input.
        let vectors: &[(&[u8], &str)] = &[
            (
                b"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"hello",
                "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
            ),
        ];
        for (input, expected) in vectors {
            assert_eq!(&sha256_hex(input), expected, "input length {}", input.len());
        }

        let lengths: &[(usize, &str)] = &[
            (
                1,
                "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb",
            ),
            (
                55,
                "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
            ),
            (
                56,
                "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
            ),
            (
                63,
                "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34",
            ),
            (
                64,
                "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
            ),
            (
                65,
                "635361c48bb9eab14198e76ea8ab7f1a41685d6ad62aa9146d301d4f17eb0ae0",
            ),
            (
                1000,
                "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3",
            ),
        ];
        for (len, expected) in lengths {
            let input = vec![b'a'; *len];
            assert_eq!(&sha256_hex(&input), expected, "{len} bytes of 'a'");
        }
    }

    #[test]
    fn a_missing_file_reads_as_empty() {
        let state = FetchState::load_from(&scratch("missing"));
        assert!(state.is_empty());
    }

    #[test]
    fn a_broken_file_reads_as_empty_rather_than_failing_a_refresh() {
        let path = scratch("broken");
        atomic::write(&path, b"nonsense", 0o644).expect("write");
        assert!(FetchState::load_from(&path).is_empty());
    }

    #[test]
    fn validators_survive_a_round_trip() {
        let path = scratch("round");
        let mut state = FetchState::default();
        state.insert(
            "https://dl-cdn.alpinelinux.org/alpine/v3.24/main/x86_64/APKINDEX.tar.gz",
            FetchRecord {
                etag: Some("W/\"abc\"".to_string()),
                last_modified: Some("Wed, 01 Jan 2025 00:00:00 GMT".to_string()),
                fetched_unix: 1_700,
                changed_unix: Some(1_600),
                bytes: 1234,
                sha256: Some("00".repeat(32)),
            },
        );
        state.save_to(&path).expect("save");
        let loaded = FetchState::load_from(&path);
        assert_eq!(loaded, state);
        let record = loaded
            .get("https://dl-cdn.alpinelinux.org/alpine/v3.24/main/x86_64/APKINDEX.tar.gz")
            .expect("entry");
        assert_eq!(record.etag.as_deref(), Some("W/\"abc\""));
        assert_eq!(record.bytes, 1234);
    }

    #[test]
    fn merging_keeps_the_newer_of_two_views_of_one_url() {
        let mut left = FetchState::default();
        left.insert(
            "u",
            FetchRecord {
                fetched_unix: 100,
                bytes: 10,
                ..Default::default()
            },
        );
        let mut right = FetchState::default();
        right.insert(
            "u",
            FetchRecord {
                fetched_unix: 50,
                bytes: 7,
                ..Default::default()
            },
        );
        right.insert(
            "v",
            FetchRecord {
                fetched_unix: 90,
                bytes: 3,
                ..Default::default()
            },
        );

        left.merge(&right);
        assert_eq!(left.get("u").expect("u").fetched_unix, 100);
        assert_eq!(left.get("v").expect("v").fetched_unix, 90);
    }

    #[test]
    fn invalidating_forces_the_next_request_to_be_unconditional() {
        let mut state = FetchState::default();
        state.insert("u", FetchRecord::default());
        assert!(state.invalidate("u"));
        assert!(state.get("u").is_none());
        assert!(!state.invalidate("u"), "removing twice is not a change");
    }
}
