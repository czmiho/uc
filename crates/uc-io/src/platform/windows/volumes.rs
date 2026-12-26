//! Drive letters, what is behind them, and taking them away.

use super::{check, last_error, wide};
use crate::volumes::{Volume, VolumeKind};
use std::{
    fs::{File, OpenOptions},
    io,
    mem::size_of,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::{
    Devices::DeviceAndDriverInstallation::{
        CM_Get_Parent, CM_Request_Device_EjectW, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        HDEVINFO, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW,
    },
    Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE},
    NetworkManagement::WNet::{CONNECT_UPDATE_PROFILE, WNetCancelConnection2W, WNetGetConnectionW},
    Storage::FileSystem::{
        BusType1394, BusTypeMmc, BusTypeSd, BusTypeUsb, GetDriveTypeW, GetLogicalDrives,
        GetVolumeInformationW, GetVolumePathNameW,
    },
    System::{
        IO::DeviceIoControl,
        Ioctl::{
            GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_EJECT_MEDIA, IOCTL_STORAGE_GET_DEVICE_NUMBER,
            IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR,
            STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
        },
        WindowsProgramming::{
            DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
        },
    },
};

fn letters() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetLogicalDrives() }
}

/// Up to the terminating zero.
pub fn text(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}

pub fn list_volumes() -> Vec<Volume> {
    let bits = letters();
    let all = (0..26u8).filter(|i| bits & (1 << i) != 0).map(|i| {
        let root = format!("{}:\\", (b'A' + i) as char);
        // SAFETY: the string is NUL-terminated. The answer does not need the disk.
        let kind = match unsafe { GetDriveTypeW(wide(Path::new(&root)).as_ptr()) } {
            DRIVE_REMOVABLE => VolumeKind::Removable,
            DRIVE_REMOTE => VolumeKind::Network,
            DRIVE_CDROM => VolumeKind::Optical,
            DRIVE_RAMDISK => VolumeKind::Memory,
            _ => VolumeKind::Fixed,
        };
        let mut v = Volume { kind, ..Volume::new(&root[..2], &root) };
        if kind == VolumeKind::Network {
            v.device = share_of(&v.label).unwrap_or_default();
            v.name = v.device.clone();
        }
        v
    });
    all.collect()
}

/// Windows keeps a recycle bin only on built-in disks.
pub fn has_trash(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(p)) = path.components().next() else { return false };
    let (Prefix::Disk(d) | Prefix::VerbatimDisk(d)) = p.kind() else { return false };
    // This much is known without waiting for a server.
    let letter = format!("{}:\\", d as char);
    // SAFETY: the string is NUL-terminated.
    if unsafe { GetDriveTypeW(wide(Path::new(&letter)).as_ptr()) } != DRIVE_FIXED {
        return false;
    }
    // Another disk may be mounted in a directory.
    let mut root = [0u16; 512];
    // SAFETY: valid strings, the buffer with its length.
    unsafe {
        GetVolumePathNameW(wide(path).as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0
            && GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED
    }
}

pub fn is_network(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(p)) = path.components().next() else { return false };
    let (Prefix::Disk(d) | Prefix::VerbatimDisk(d)) = p.kind() else {
        return matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..));
    };
    let letter = format!("{}:\\", d as char);
    // SAFETY: the string is NUL-terminated.
    unsafe { GetDriveTypeW(wide(Path::new(&letter)).as_ptr()) == DRIVE_REMOTE }
}

/// `\\server\share` behind a drive letter.
pub fn share_of(letter: &str) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: valid string and buffer with its length.
    let r =
        unsafe { WNetGetConnectionW(wide(Path::new(letter)).as_ptr(), buf.as_mut_ptr(), &mut len) };
    (r == 0).then(|| text(&buf))
}

pub fn describe(v: &mut Volume) {
    let (mut name, mut fs) = ([0u16; 261], [0u16; 261]);
    // SAFETY: valid string and buffers with their lengths.
    let ok = unsafe {
        GetVolumeInformationW(
            wide(&v.path).as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok != 0 {
        v.file_system = text(&fs);
        if v.kind != VolumeKind::Network {
            v.name = text(&name);
        }
    }
    v.space = super::space(&v.path).ok().filter(|s| s.total > 0);
    // Disks in USB cases call themselves fixed.
    if v.kind == VolumeKind::Fixed && on_removable_bus(&v.label) {
        v.kind = VolumeKind::Removable;
    }
}

fn open_device(path: &str, access: u32) -> io::Result<File> {
    OpenOptions::new().access_mode(access).open(path)
}

/// # Safety
/// `I` and `O` must be what the control code reads and writes.
pub unsafe fn control<I, O>(
    f: &File,
    code: u32,
    input: Option<&I>,
    out: &mut O,
) -> io::Result<u32> {
    let mut n = 0;
    // SAFETY: both buffers are valid for their size; the rest is up to the caller.
    check(unsafe {
        DeviceIoControl(
            f.as_raw_handle() as _,
            code,
            input.map_or(null(), |i| (i as *const I).cast()),
            input.map_or(0, |_| size_of::<I>() as u32),
            (out as *mut O).cast(),
            size_of::<O>() as u32,
            &mut n,
            null_mut(),
        )
    })?;
    Ok(n)
}

fn on_removable_bus(letter: &str) -> bool {
    let Ok(f) = open_device(&format!(r"\\.\{letter}"), 0) else { return false };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    // SAFETY: all fields are plain numbers.
    let mut d: STORAGE_DEVICE_DESCRIPTOR = unsafe { std::mem::zeroed() };
    // SAFETY: the types belong to this code; a longer answer is cut off.
    let r = unsafe { control(&f, IOCTL_STORAGE_QUERY_PROPERTY, Some(&query), &mut d) };
    r.is_ok() && [BusTypeUsb, BusTypeSd, BusTypeMmc, BusType1394].contains(&d.BusType)
}

fn device_number(f: &File) -> io::Result<(u32, u32)> {
    let mut n = STORAGE_DEVICE_NUMBER::default();
    // SAFETY: the types belong to this code.
    unsafe { control::<(), _>(f, IOCTL_STORAGE_GET_DEVICE_NUMBER, None, &mut n) }?;
    Ok((n.DeviceType, n.DeviceNumber))
}

struct Devices(HDEVINFO);
impl Drop for Devices {
    fn drop(&mut self) {
        // SAFETY: the list is valid and released once.
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

/// The device node of the disk with this number.
fn disk_node(number: (u32, u32)) -> io::Result<u32> {
    // SAFETY: valid class, no parent window.
    let list = unsafe {
        SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_DISK,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if list == INVALID_HANDLE_VALUE as HDEVINFO {
        return Err(last_error());
    }
    let list = Devices(list);
    for i in 0.. {
        let mut face = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: valid list, class and output structure.
        check(unsafe {
            SetupDiEnumDeviceInterfaces(list.0, null(), &GUID_DEVINTERFACE_DISK, i, &mut face)
        })?;
        // Aligned for the structure at its start.
        let mut buf = [0u32; 512];
        let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        let mut node =
            SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        // SAFETY: the buffer is larger than the structure, whose size field tells
        // its fixed part; the path after it ends with a zero within the buffer.
        let path = unsafe {
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let size = size_of_val(&buf) as u32;
            let ok = SetupDiGetDeviceInterfaceDetailW(
                list.0,
                &face,
                detail,
                size,
                null_mut(),
                &mut node,
            );
            if ok == 0 {
                continue;
            }
            let start = (&raw const (*detail).DevicePath).cast::<u16>();
            text(std::slice::from_raw_parts(start, size as usize / 2 - 2))
        };
        if open_device(&path, 0).and_then(|f| device_number(&f)).is_ok_and(|n| n == number) {
            return Ok(node.DevInst);
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

pub fn eject(v: &Volume) -> io::Result<()> {
    match v.kind {
        VolumeKind::Network => {
            // SAFETY: the string is NUL-terminated.
            let r = unsafe {
                WNetCancelConnection2W(
                    wide(Path::new(&v.label)).as_ptr(),
                    CONNECT_UPDATE_PROFILE,
                    0,
                )
            };
            if r == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(r as i32)) }
        }
        VolumeKind::Optical => {
            let f = open_device(&format!(r"\\.\{}", v.label), GENERIC_READ)?;
            // SAFETY: this code has neither input nor output.
            unsafe { control::<(), ()>(&f, IOCTL_STORAGE_EJECT_MEDIA, None, &mut ()) }.map(drop)
        }
        _ => {
            let number = device_number(&open_device(&format!(r"\\.\{}", v.label), 0)?)?;
            let mut parent = 0;
            // SAFETY: valid output pointer.
            if unsafe { CM_Get_Parent(&mut parent, disk_node(number)?, 0) } != CR_SUCCESS {
                return Err(io::ErrorKind::NotFound.into());
            }
            let mut last = String::new();
            // Caches are written out on the first attempt.
            for _ in 0..3 {
                let (mut why, mut who) = (0, [0u16; 261]);
                // SAFETY: valid outputs with their length.
                let r =
                    unsafe { CM_Request_Device_EjectW(parent, &mut why, who.as_mut_ptr(), 261, 0) };
                if r == CR_SUCCESS && why == 0 {
                    return Ok(());
                }
                last = text(&who);
                std::thread::sleep(Duration::from_millis(400));
            }
            let e = "the disk is still in use";
            Err(io::Error::other(if last.is_empty() { e.into() } else { format!("{e} ({last})") }))
        }
    }
}

/// There is a message for this, but only for programs with a window procedure
/// of their own. Asking for the letters does not touch any disk.
pub struct VolumeWatcher(u32);

impl VolumeWatcher {
    pub fn new() -> Self {
        Self(letters())
    }

    pub fn wait(&mut self) {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let now = letters();
            if std::mem::replace(&mut self.0, now) != now {
                return;
            }
        }
    }
}
