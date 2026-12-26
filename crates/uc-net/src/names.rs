//! Servers send names as bytes, usually but not always UTF-8.
//!
//! Bytes that are not valid UTF-8 are mapped to U+F780..U+F7FF, a private area,
//! and back. So every file can be addressed. Should a name really contain such a
//! character, its bytes are treated as invalid ones, so that no two names of the
//! server look the same.

const BASE: u32 = 0xF700;

pub fn decode(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len());
    let byte = |b: &u8| char::from_u32(BASE + *b as u32);
    for c in b.utf8_chunks() {
        for c in c.valid().chars() {
            if matches!(c as u32, 0xF780..=0xF7FF) {
                out.extend(c.encode_utf8(&mut [0; 4]).as_bytes().iter().filter_map(byte));
            } else {
                out.push(c);
            }
        }
        out.extend(c.invalid().iter().filter_map(byte));
    }
    out
}

pub fn encode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for c in s.chars() {
        match c as u32 {
            n @ 0xF780..=0xF7FF => out.push((n - BASE) as u8),
            _ => out.extend(c.encode_utf8(&mut [0; 4]).bytes()),
        }
    }
    out
}

#[cfg(test)]
#[test]
fn every_byte_survives() {
    let all: Vec<u8> = (0..=255).chain("žluťoučký 🦀".bytes()).chain([0xff, b'a', 0xc3]).collect();
    assert_eq!(encode(&decode(&all)), all);
    assert_eq!(decode("ěš".as_bytes()), "ěš");
    let tricky = "\u{f7ff}".as_bytes();
    assert_ne!(decode(tricky), decode(&[0xff]));
    assert_eq!(encode(&decode(tricky)), tricky);
}
