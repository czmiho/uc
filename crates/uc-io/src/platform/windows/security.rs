//! Owners and access lists.

use super::{native, volumes::text, wide};
use crate::security::{AccessEntry, AccessList, Rights};
use std::{
    ffi::c_void,
    io,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_REVISION,
        Authorization::{
            ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
        },
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetSecurityDescriptorControl,
        INHERIT_ONLY_ACE, INHERITED_ACE, InitializeAcl, LookupAccountSidW,
        OBJECT_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    },
    System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
};

fn result(code: u32) -> io::Result<()> {
    if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
}

/// Owner and list point into the descriptor.
struct Security {
    descriptor: PSECURITY_DESCRIPTOR,
    owner: PSID,
    list: *mut ACL,
}
impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: allocated by the system for us, released once.
        unsafe { LocalFree(self.descriptor) };
    }
}

impl Security {
    fn of(path: &Path) -> io::Result<Self> {
        let mut s = Self { descriptor: null_mut(), owner: null_mut(), list: null_mut() };
        // SAFETY: valid string and output pointers.
        result(unsafe {
            GetNamedSecurityInfoW(
                wide(path).as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut s.owner,
                null_mut(),
                &mut s.list,
                null_mut(),
                &mut s.descriptor,
            )
        })?;
        Ok(s)
    }

    fn protected(&self) -> bool {
        let (mut control, mut revision) = (0, 0);
        // SAFETY: valid descriptor and output pointers.
        unsafe { GetSecurityDescriptorControl(self.descriptor, &mut control, &mut revision) };
        control & SE_DACL_PROTECTED != 0
    }

    /// `None`: no list at all, everybody may do everything.
    fn entries(&self) -> Option<impl Iterator<Item = &ACE_HEADER>> {
        // SAFETY: a valid list or none.
        let n = unsafe { self.list.as_ref() }?.AceCount;
        Some((0..n as u32).filter_map(|i| {
            let mut entry: *mut c_void = null_mut();
            // SAFETY: the list lives as long as the descriptor.
            unsafe {
                if GetAce(self.list, i, &mut entry) == 0 {
                    return None;
                }
                entry.cast::<ACE_HEADER>().as_ref()
            }
        }))
    }

    /// Does somebody want it differently from the directory above?
    fn is_own(&self) -> bool {
        let own = |a: &ACE_HEADER| a.AceFlags as u32 & INHERITED_ACE == 0;
        self.protected() || self.entries().is_some_and(|mut e| e.any(own))
    }

    /// Entries from above are made anew from the directory of `path`.
    fn put_list(&self, path: &Path) -> io::Result<()> {
        let kind = if self.protected() {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        set(path, DACL_SECURITY_INFORMATION | kind, null_mut(), self.list)
    }
}

fn set(
    path: &Path,
    what: OBJECT_SECURITY_INFORMATION,
    owner: PSID,
    list: *const ACL,
) -> io::Result<()> {
    // SAFETY: valid string; what is not set may be null.
    result(unsafe {
        SetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            what,
            owner,
            null_mut(),
            list,
            null(),
        )
    })
}

/// `COMPUTER\name`, or the number when nobody knows it.
fn name_of(sid: PSID) -> String {
    let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
    let (mut n, mut d, mut kind) = (256, 256, 0);
    // SAFETY: valid identity and buffers with their lengths.
    let ok = unsafe {
        LookupAccountSidW(
            null(),
            sid,
            name.as_mut_ptr(),
            &mut n,
            domain.as_mut_ptr(),
            &mut d,
            &mut kind,
        )
    };
    if ok != 0 {
        return match text(&domain) {
            d if d.is_empty() => text(&name),
            d => format!("{d}\\{}", text(&name)),
        };
    }
    let mut s: *mut u16 = null_mut();
    // SAFETY: the string ends with a zero and is released once.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut s) == 0 {
            return String::new();
        }
        let n = (0..).take_while(|i| *s.add(*i) != 0).count();
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s.cast());
        out
    }
}

fn rights(mask: u32) -> Rights {
    const SYNCHRONIZE: u32 = 0x10_0000;
    match mask | SYNCHRONIZE {
        m if m & 0x1000_0000 != 0 || m & 0x1f_01ff == 0x1f_01ff => Rights::Full,
        0x13_01bf => Rights::Modify,
        0x12_00a9 => Rights::ReadExecute,
        0x12_0089 => Rights::Read,
        0x12_0116 | 0x10_0116 => Rights::Write,
        _ => Rights::Special,
    }
}

pub fn access_list(path: &Path) -> io::Result<AccessList> {
    let s = Security::of(&native(path))?;
    let mut out =
        AccessList { owner: name_of(s.owner), protected: s.protected(), entries: Vec::new() };
    for a in s.entries().into_iter().flatten() {
        let kind = a.AceType as u32;
        let flags = a.AceFlags as u32;
        if flags & INHERIT_ONLY_ACE != 0
            || ![ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE].contains(&kind)
        {
            continue;
        }
        // SAFETY: both kinds have this layout, the identity follows the mask.
        let (mask, sid) = unsafe {
            let a = (a as *const ACE_HEADER).cast::<ACCESS_ALLOWED_ACE>();
            ((*a).Mask, (&raw const (*a).SidStart).cast_mut().cast())
        };
        out.entries.push(AccessEntry {
            who: name_of(sid),
            allow: kind == ACCESS_ALLOWED_ACE_TYPE,
            rights: rights(mask),
            inherited: flags & INHERITED_ACE != 0,
        });
    }
    Ok(out)
}

/// Only what comes from the directory above, as `icacls /reset` does.
pub fn reset_access(path: &Path) -> io::Result<()> {
    let mut empty = [0u32; 4];
    let list = empty.as_mut_ptr().cast::<ACL>();
    // SAFETY: the buffer is aligned and larger than the head of a list.
    if unsafe { InitializeAcl(list, size_of_val(&empty) as u32, ACL_REVISION) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let what = DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION;
    set(&native(path), what, null_mut(), list)
}

/// Owner and access list; what comes from above is made anew at the new place.
pub fn copy_security(src: &Path, dst: &Path, warnings: &mut Vec<String>) {
    let copy = || -> io::Result<()> {
        let (from, to) = (Security::of(src)?, Security::of(dst)?);
        if from.is_own() || to.is_own() {
            from.put_list(dst)?;
        }
        // SAFETY: both identities are valid.
        if unsafe { EqualSid(from.owner, to.owner) } == 0
            && let Err(e) = set(dst, OWNER_SECURITY_INFORMATION, from.owner, null())
        {
            warnings.push(format!("owner {} not kept: {e}", name_of(from.owner)));
        }
        Ok(())
    };
    if let Err(e) = { copy }() {
        warnings.push(format!("NTFS permissions not kept: {e}"));
    }
}

/// A file that takes the place of another one is open to nobody else.
pub fn keep_security(replaced: &Path, new: &Path, warnings: &mut Vec<String>) {
    // Other file systems have none, and what cannot be read cannot be kept.
    let Ok(old) = Security::of(replaced) else { return };
    if old.is_own()
        && let Err(e) = old.put_list(new)
    {
        warnings.push(format!("permissions of the replaced file not kept: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_copied_and_reset() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        for p in [&a, &b] {
            std::fs::write(p, "x").unwrap();
        }
        let icacls = |args: &[&str]| {
            let o = std::process::Command::new("icacls").arg(&a).args(args).output().unwrap();
            assert!(o.status.success(), "{o:?}");
        };
        icacls(&["/inheritance:d"]);
        icacls(&["/grant", "*S-1-1-0:(R)"]);
        let from = access_list(&a).unwrap();
        assert!(from.protected && !from.owner.is_empty());
        assert!(from.entries.iter().any(|e| e.allow && !e.inherited && e.rights == Rights::Read));
        let mut w = Vec::new();
        copy_security(&a, &b, &mut w);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(access_list(&b).unwrap(), from);
        reset_access(&b).unwrap();
        let now = access_list(&b).unwrap();
        assert!(!now.protected && now.entries.iter().all(|e| e.inherited), "{now:?}");
        // `b.` is another file than `b`.
        let odd = d.path().join("b.");
        std::fs::write(&*native(&odd), "x").unwrap();
        copy_security(&a, &native(&odd), &mut w);
        assert!(access_list(&odd).unwrap().protected && !access_list(&b).unwrap().protected);
        reset_access(&b).unwrap();
        assert!(access_list(&odd).unwrap().protected);
        std::fs::remove_file(&*native(&odd)).unwrap();
        // Nothing of its own: the new file is left as it is.
        std::fs::write(d.path().join("c"), "y").unwrap();
        keep_security(&a, &d.path().join("c"), &mut w);
        assert_eq!(access_list(&d.path().join("c")).unwrap(), from);
    }
}
