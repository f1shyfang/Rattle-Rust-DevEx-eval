//! Shared fixtures for the integration tests.
//!
//! Every fixture lives in an owned directory under the system temp directory,
//! created exclusively with mode 0o700 and removed when the fixture drops.

#![allow(dead_code)]

use std::ffi::OsStr;
use std::path::PathBuf;

use ouch::fsops::{DirFd, OwnedDir};
use ouch::limits::{ByteBudget, RAW_ENTRY_BUDGET};

/// An owned fixture root: `base` is its path, `root` keeps it alive.
pub struct Fixture {
    pub base: PathBuf,
    root: OwnedDir,
}

impl Fixture {
    pub fn new(label: &str) -> Self {
        let temp = std::env::temp_dir();
        let parent = DirFd::open_path(&temp).expect("open the system temp directory");
        let root = OwnedDir::create_unique(&parent, &format!("ouch-test-{label}"))
            .expect("create the fixture root");
        let base = temp.join(root.name());
        Self { base, root }
    }

    pub fn dir(&self) -> &DirFd {
        self.root.dir()
    }

    pub fn owned(&mut self) -> &mut OwnedDir {
        &mut self.root
    }

    /// Remove files a test created through another API (the CLI, `publish`)
    /// that the owned root does not track, so the root can be removed on drop.
    pub fn clear(&self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// Read a whole file through the bounded primitives.
pub fn read_file(dir: &DirFd, name: &OsStr) -> Vec<u8> {
    let file = dir.open_file(name).expect("open the file");
    file.read_to_end_bounded(ByteBudget::new("raw entry", RAW_ENTRY_BUDGET))
        .expect("read the file")
}

/// Ordinary binary data: every byte value, then a deterministic tail that does
/// not compress well.
pub fn sample_bytes(len: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(len);
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    for index in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let byte = if index < 256 {
            index as u8
        } else {
            (state >> 33) as u8
        };
        bytes.push(byte);
    }
    bytes
}

/// Builders for hand written archives, so tests can present headers the writer
/// itself would refuse.
pub mod raw {
    /// Length of one archive block.
    pub const BLOCK: usize = 512;

    fn put_octal(field: &mut [u8], value: u64) {
        let digits = field.len() - 1;
        let text = format!("{value:0width$o}", width = digits);
        assert!(text.len() <= digits, "value {value} does not fit");
        field[..digits].copy_from_slice(text.as_bytes());
        field[digits] = 0;
    }

    /// One header assembled field by field.
    #[derive(Clone)]
    pub struct RawHeader {
        pub name: Vec<u8>,
        pub prefix: Vec<u8>,
        pub typeflag: u8,
        pub size: u64,
        pub mode: u64,
        pub magic: [u8; 6],
        pub version: [u8; 2],
        pub linkname: Vec<u8>,
        pub base256_size: bool,
    }

    impl Default for RawHeader {
        fn default() -> Self {
            Self {
                name: Vec::new(),
                prefix: Vec::new(),
                typeflag: b'0',
                size: 0,
                mode: 0o644,
                magic: *b"ustar\0",
                version: *b"00",
                linkname: Vec::new(),
                base256_size: false,
            }
        }
    }

    impl RawHeader {
        pub fn file(name: &[u8], size: u64) -> Self {
            Self {
                name: name.to_vec(),
                size,
                ..Self::default()
            }
        }

        pub fn dir(name: &[u8]) -> Self {
            let mut full = name.to_vec();
            full.push(b'/');
            Self {
                name: full,
                typeflag: b'5',
                mode: 0o755,
                ..Self::default()
            }
        }

        pub fn build(&self) -> [u8; BLOCK] {
            let mut block = [0u8; BLOCK];
            assert!(self.name.len() <= 100);
            assert!(self.prefix.len() <= 155);
            block[..self.name.len()].copy_from_slice(&self.name);
            put_octal(&mut block[100..108], self.mode);
            put_octal(&mut block[108..116], 0);
            put_octal(&mut block[116..124], 0);
            if self.base256_size {
                block[124] = 0x80;
            } else {
                put_octal(&mut block[124..136], self.size);
            }
            put_octal(&mut block[136..148], 0);
            block[148..156].fill(b' ');
            block[156] = self.typeflag;
            block[157..157 + self.linkname.len()].copy_from_slice(&self.linkname);
            block[257..263].copy_from_slice(&self.magic);
            block[263..265].copy_from_slice(&self.version);
            block[345..345 + self.prefix.len()].copy_from_slice(&self.prefix);
            let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
            let text = format!("{sum:06o}\0 ");
            block[148..156].copy_from_slice(text.as_bytes());
            block
        }
    }

    /// Recompute the checksum of a block that a test edited by hand.
    pub fn reseal(mut block: [u8; BLOCK]) -> [u8; BLOCK] {
        block[148..156].fill(b' ');
        let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
        let text = format!("{sum:06o}\0 ");
        block[148..156].copy_from_slice(text.as_bytes());
        block
    }

    /// An archive assembled from headers, payloads and an end marker.
    #[derive(Default)]
    pub struct RawArchive {
        bytes: Vec<u8>,
    }

    impl RawArchive {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn header(mut self, header: &RawHeader) -> Self {
            self.bytes.extend_from_slice(&header.build());
            self
        }

        pub fn payload(mut self, payload: &[u8]) -> Self {
            self.bytes.extend_from_slice(payload);
            let padding = (BLOCK - payload.len() % BLOCK) % BLOCK;
            self.bytes.extend(std::iter::repeat(0u8).take(padding));
            self
        }

        pub fn entry(self, header: &RawHeader, payload: &[u8]) -> Self {
            self.header(header).payload(payload)
        }

        pub fn raw(mut self, bytes: &[u8]) -> Self {
            self.bytes.extend_from_slice(bytes);
            self
        }

        /// Finish with the two zero blocks of an end-of-archive marker.
        pub fn finish(mut self) -> Vec<u8> {
            self.bytes.extend(std::iter::repeat(0u8).take(2 * BLOCK));
            self.bytes
        }

        /// Finish without any end-of-archive marker.
        pub fn truncate(self) -> Vec<u8> {
            self.bytes
        }
    }
}
