//! A packer plugin for the tests. Its archive is a text file: `UCSAMPLE` and
//! then a line `name|contents` for each entry. Contents with an exclamation
//! mark make it misbehave as real plugins do.

use std::{
    ffi::{c_int, c_void},
    io::Write,
    sync::Mutex,
};

pub type Progress = unsafe extern "system" fn(*const c_void, c_int) -> c_int;

pub struct Archive {
    entries: Vec<(String, String)>,
    at: usize,
    progress: Option<Progress>,
}

pub static INI: Mutex<Vec<u8>> = Mutex::new(Vec::new());

pub fn open(path: &str) -> Result<*mut Archive, c_int> {
    let text = std::fs::read_to_string(path).map_err(|_| 15)?;
    let mut lines = text.lines();
    if lines.next() != Some("UCSAMPLE") {
        return Err(14);
    }
    let entries =
        lines.filter_map(|l| l.split_once('|')).map(|(a, b)| (a.into(), b.into())).collect();
    Ok(Box::into_raw(Box::new(Archive { entries, at: 0, progress: None })))
}

pub fn recognize(path: &str) -> c_int {
    std::fs::read(path).is_ok_and(|b| b.starts_with(b"UCSAMPLE")).into()
}

impl Archive {
    pub fn next(&self) -> Option<(&str, u64)> {
        let (name, data) = self.entries.get(self.at)?;
        let size = match data.strip_prefix("!huge ") {
            Some(n) => n.parse().unwrap(),
            None => data.len() as u64,
        };
        Some((name, size))
    }

    pub fn process(&mut self, operation: c_int, to: Option<String>) -> c_int {
        let (_, data) = &self.entries[self.at];
        self.at += 1;
        if operation == 0 {
            return 0;
        }
        match data.as_str() {
            "!crash" => unsafe { std::ptr::null_mut::<u8>().write_volatile(1) },
            "!hang" => loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            },
            // Goes on until it is cancelled.
            "!long" => loop {
                std::thread::sleep(std::time::Duration::from_millis(1));
                if self.progress.is_some_and(|p| unsafe { p(std::ptr::null(), 1000) } == 0) {
                    return 21;
                }
            },
            "!bad" => return 12,
            // Succeeds without writing anything.
            "!catalog" => return 0,
            "!print" => println!("{{\"is\":\"done\"}}"),
            _ => {}
        }
        let Some(to) = to else { return 0 };
        let data = if data == "!ini" { INI.lock().unwrap().clone() } else { data.clone().into() };
        if std::fs::File::create(to).and_then(|mut f| f.write_all(&data)).is_err() {
            return 16;
        }
        if let Some(p) = self.progress {
            unsafe { p(std::ptr::null(), data.len() as c_int) };
        }
        0
    }
}

#[repr(C)]
pub struct OpenData {
    pub name: *const c_void,
    pub mode: c_int,
    pub result: c_int,
}

#[unsafe(no_mangle)]
unsafe extern "system" fn CloseArchive(a: *mut Archive) -> c_int {
    drop(unsafe { Box::from_raw(a) });
    0
}

#[unsafe(no_mangle)]
unsafe extern "system" fn GetPackerCaps() -> c_int {
    4 | 64
}

pub fn set_progress(a: *mut Archive, p: Progress) {
    unsafe { (*a).progress = Some(p) };
}
