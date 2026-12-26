//! Passwords that Total Commander and WinSCP protect with a master password.
//!
//! Both use the scheme of WinZip AES-256: PBKDF2 gives a key for AES in
//! counter mode and one for a shortened HMAC-SHA1. They differ in the hash and
//! the rounds of PBKDF2, the salt, and in what is inside.

use aes::Aes256;
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::Sha256;
use uc_core::text::TextEncoding;
use zeroize::Zeroizing;

/// Salt of WinSCP and of Total Commander.
const SALT: usize = 16;
const TC_SALT: usize = 32;
const MAC: usize = 10;

type Keys = Zeroizing<[u8; 64]>;

fn winscp_keys(password: &str, salt: &[u8]) -> Keys {
    let mut k = Zeroizing::new([0; 64]);
    pbkdf2::pbkdf2_hmac::<Sha1>(password.as_bytes(), salt, 1000, &mut k[..]);
    k
}

fn tc_keys(password: &str, salt: &[u8]) -> Keys {
    let mut k = Zeroizing::new([0; 64]);
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, 3000, &mut k[..]);
    k
}

fn apply_cipher(keys: &[u8; 64], data: &mut [u8]) {
    let mut first = [0; 16];
    first[0] = 1;
    let key: [u8; 32] = std::array::from_fn(|i| keys[i]);
    ctr::Ctr64LE::<Aes256>::new(&key.into(), &first.into()).apply_keystream(data);
}

fn authentic(keys: &[u8; 64], data: &[u8], mac: &[u8]) -> bool {
    Hmac::<Sha1>::new_from_slice(&keys[32..])
        .is_ok_and(|h| h.chain_update(data).verify_truncated_left(mac).is_ok())
}

/// Is this the master password of WinSCP? `verifier` is salt, random data and its code.
pub fn is_right(password: &str, verifier: &[u8]) -> bool {
    if verifier.len() != 2 * SALT + MAC {
        return false;
    }
    let (salt, rest) = verifier.split_at(SALT);
    let (data, mac) = rest.split_at(SALT);
    let (k, mut data) = (winscp_keys(password, salt), data.to_vec());
    apply_cipher(&k, &mut data);
    authentic(&k, &data, mac)
}

/// `data` is salt, encrypted text and its code. `None` if the code is wrong.
fn open(data: &[u8], salt: usize, keys: impl Fn(&[u8]) -> Keys) -> Option<Zeroizing<Vec<u8>>> {
    let (salt, rest) = data.split_at_checked(salt)?;
    let (text, mac) = rest.split_at_checked(rest.len().checked_sub(MAC)?)?;
    let k = keys(salt);
    if !authentic(&k, text, mac) {
        return None;
    }
    let mut text = Zeroizing::new(text.to_vec());
    apply_cipher(&k, &mut text);
    Some(text)
}

pub fn decrypt_winscp(password: &str, data: &[u8]) -> Option<String> {
    unscramble(&mut open(data, SALT, |s| winscp_keys(password, s))?)
}

/// The text ends with a zero byte.
pub fn decrypt_tc(password: &str, data: &[u8]) -> Option<String> {
    let text = open(data, TC_SALT, |s| tc_keys(password, s))?;
    let text = text.split(|b| *b == 0).next()?;
    Some(TextEncoding::detect(text).decode(text))
}

/// Padding without digits, the length as three digits (the lowest first), the
/// password; each byte then depends on those before it.
fn unscramble(b: &mut [u8]) -> Option<String> {
    let mut last = 31;
    for c in b.iter_mut() {
        let at = TABLE.iter().position(|t| t == c)? as i32;
        let mut x = at - 1 - last % 255;
        if x <= 0 {
            x += 255;
        }
        *c = x as u8;
        last = (last + x) % 255 + 1;
    }
    let start = b.iter().position(u8::is_ascii_digit)?;
    let (digits, text) = b[start..].split_at_checked(3)?;
    let mut len = 0;
    for d in digits.iter().rev() {
        len = len * 10 + usize::from(d.checked_sub(b'0').filter(|d| *d < 10)?);
    }
    (text.len() == len).then(|| String::from_utf8(text.to_vec()).ok()).flatten()
}

/// Fixed part of the file format, the same as in WinSCP.
#[rustfmt::skip]
const TABLE: [u8; 256] = [
    0, 223, 235, 233, 240, 185, 88, 102, 22, 130, 27, 53, 79, 125, 66, 201,
    90, 71, 51, 60, 134, 104, 172, 244, 139, 84, 91, 12, 123, 155, 237, 151,
    192, 6, 87, 32, 211, 38, 149, 75, 164, 145, 52, 200, 224, 226, 156, 50,
    136, 190, 232, 63, 129, 209, 181, 120, 28, 99, 168, 94, 198, 40, 238, 112,
    55, 217, 124, 62, 227, 30, 36, 242, 208, 138, 174, 231, 26, 54, 214, 148,
    37, 157, 19, 137, 187, 111, 228, 39, 110, 17, 197, 229, 118, 246, 153, 80,
    21, 128, 69, 117, 234, 35, 58, 67, 92, 7, 132, 189, 5, 103, 10, 15,
    252, 195, 70, 147, 241, 202, 107, 49, 20, 251, 133, 76, 204, 73, 203, 135,
    184, 78, 194, 183, 1, 121, 109, 11, 143, 144, 171, 161, 48, 205, 245, 46,
    31, 72, 169, 131, 239, 160, 25, 207, 218, 146, 43, 140, 127, 255, 81, 98,
    42, 115, 173, 142, 114, 13, 2, 219, 57, 56, 24, 126, 3, 230, 47, 215,
    9, 44, 159, 33, 249, 18, 93, 95, 29, 113, 220, 89, 97, 182, 248, 64,
    68, 34, 4, 82, 74, 196, 213, 165, 179, 250, 108, 254, 59, 14, 236, 175,
    85, 199, 83, 106, 77, 178, 167, 225, 45, 247, 163, 158, 8, 221, 61, 191,
    119, 16, 253, 105, 186, 23, 170, 100, 216, 65, 162, 122, 150, 176, 154, 193,
    206, 222, 188, 152, 210, 243, 96, 41, 86, 180, 101, 177, 166, 141, 212, 116,
];
