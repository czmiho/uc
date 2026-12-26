//! Checksums and the `.sfv` / `.md5` / `.sha256` file formats.

use md5::{Digest, Md5};
use sha2::{Sha256, Sha512};
use std::io::Read;
use uc_core::{VfsError, VfsErrorKind, VfsResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Algorithm {
    Crc32,
    Md5,
    Sha256,
    Sha512,
    Blake3,
}

impl Algorithm {
    pub const ALL: [Self; 5] = [Self::Crc32, Self::Md5, Self::Sha256, Self::Sha512, Self::Blake3];
    pub fn name(self) -> &'static str {
        ["CRC32", "MD5", "SHA-256", "SHA-512", "BLAKE3"][self as usize]
    }
    pub fn extension(self) -> &'static str {
        ["sfv", "md5", "sha256", "sha512", "b3"][self as usize]
    }
    pub fn from_extension(e: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.extension().eq_ignore_ascii_case(e))
    }
}

enum State {
    Crc32(crc32fast::Hasher),
    Md5(Md5),
    Sha256(Sha256),
    Sha512(Sha512),
    Blake3(Box<blake3::Hasher>),
}

pub struct Hasher(State);

impl Hasher {
    pub fn new(a: Algorithm) -> Self {
        Self(match a {
            Algorithm::Crc32 => State::Crc32(crc32fast::Hasher::new()),
            Algorithm::Md5 => State::Md5(Md5::new()),
            Algorithm::Sha256 => State::Sha256(Sha256::new()),
            Algorithm::Sha512 => State::Sha512(Sha512::new()),
            Algorithm::Blake3 => State::Blake3(Box::default()),
        })
    }
    pub fn update(&mut self, b: &[u8]) {
        match &mut self.0 {
            State::Crc32(h) => h.update(b),
            State::Md5(h) => h.update(b),
            State::Sha256(h) => h.update(b),
            State::Sha512(h) => h.update(b),
            State::Blake3(h) => {
                h.update(b);
            }
        }
    }
    pub fn finish(self) -> String {
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect();
        match self.0 {
            State::Crc32(h) => format!("{:08X}", h.finalize()),
            State::Md5(h) => hex(&h.finalize()),
            State::Sha256(h) => hex(&h.finalize()),
            State::Sha512(h) => hex(&h.finalize()),
            State::Blake3(h) => h.finalize().to_hex().to_string(),
        }
    }
}

/// `progress` receives the bytes just read and may abort with an error.
pub fn hash_reader(
    mut r: impl Read,
    algorithm: Algorithm,
    progress: &dyn Fn(u64) -> VfsResult<()>,
) -> VfsResult<String> {
    let mut h = Hasher::new(algorithm);
    let mut buf = vec![0; 256 * 1024];
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(h.finish()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        h.update(&buf[..n]);
        progress(n as u64)?;
    }
}

/// Lines of a checksum file. SFV puts the name first, the others the hash.
pub fn write_list(a: Algorithm, items: &[(String, String)]) -> String {
    items
        .iter()
        .map(|(name, hash)| match a {
            Algorithm::Crc32 => format!("{name} {hash}\n"),
            _ => format!("{hash} *{name}\n"),
        })
        .collect()
}

pub fn parse_list(a: Algorithm, text: &str) -> VfsResult<Vec<(String, String)>> {
    let bad = |l: &str| VfsError::new(VfsErrorKind::InvalidInput, format!("invalid line: {l}"));
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty() && !l.starts_with(';'))
        .map(|l| {
            let (name, hash) = if a == Algorithm::Crc32 {
                l.rsplit_once(' ').ok_or_else(|| bad(l))?
            } else {
                let (h, n) = l.split_once(' ').ok_or_else(|| bad(l))?;
                (n.strip_prefix(['*', ' ']).unwrap_or(n), h)
            };
            if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(bad(l));
            }
            Ok((name.trim_end().to_string(), hash.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        let h = |a| hash_reader(&b"abc"[..], a, &|_| Ok(())).unwrap();
        assert_eq!(h(Algorithm::Crc32), "352441C2");
        assert_eq!(h(Algorithm::Md5), "900150983cd24fb0d6963f7d28e17f72");
        assert!(h(Algorithm::Sha256).starts_with("ba7816bf8f01cfea"));
        assert!(h(Algorithm::Sha512).starts_with("ddaf35a193617aba"));
        assert!(h(Algorithm::Blake3).starts_with("6437b3ac38465133"));
    }

    #[test]
    fn lists_round_trip() {
        for a in Algorithm::ALL {
            let v = vec![("my file.txt".to_string(), "00ff00ff".to_string())];
            assert_eq!(parse_list(a, &write_list(a, &v)).unwrap(), v);
        }
        assert!(parse_list(Algorithm::Md5, "zz *x").is_err());
        assert!(parse_list(Algorithm::Crc32, "; comment\r\n").unwrap().is_empty());
    }
}
