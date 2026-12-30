//! What is written inside of files: when and with what a photo was taken, who
//! sings a song.

use lofty::{file::TaggedFileExt, probe::Probe, tag::Accessor};
use std::io::{BufReader, Cursor, Read, Seek};
use uc_core::{FileEntry, FileKind, ReadSeek, Vfs, VfsResult};

/// The fields of the placeholder `[=…]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Taken,
    Camera,
    Width,
    Height,
    Artist,
    Title,
    Album,
    Track,
    Year,
}

impl Field {
    pub const ALL: [(&'static str, Self); 9] = [
        ("taken", Self::Taken),
        ("camera", Self::Camera),
        ("width", Self::Width),
        ("height", Self::Height),
        ("artist", Self::Artist),
        ("title", Self::Title),
        ("album", Self::Album),
        ("track", Self::Track),
        ("year", Self::Year),
    ];
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Data {
    /// Photos do not say in which time zone.
    pub taken: Option<jiff::civil::DateTime>,
    pub camera: String,
    pub size: Option<[u32; 2]>,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub track: Option<u32>,
    pub year: Option<u16>,
}

/// From servers and archives only this much is read. Cameras and players put
/// their data at the beginning.
const HEAD: u64 = 1 << 20;

impl Data {
    /// Nothing, when the file has no such data. Fails only when it cannot be
    /// read at all.
    pub fn read(vfs: &dyn Vfs, e: &FileEntry) -> VfsResult<Self> {
        if !matches!(e.meta.kind, FileKind::File | FileKind::Symlink { to_dir: false }) {
            return Ok(Self::default());
        }
        let c = vfs.capabilities();
        if c.random_access && !c.remote {
            return Ok(Self::of(vfs.open_seek(&e.path)?));
        }
        let mut b = Vec::new();
        vfs.open_read(&e.path, 0)?.take(HEAD).read_to_end(&mut b)?;
        Ok(Self::of(Box::new(Cursor::new(b))))
    }

    fn of(f: Box<dyn ReadSeek>) -> Self {
        let mut f = BufReader::new(f);
        let mut d = Self::default();
        // Damaged files may trip a decoder in ways it does not expect.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut head = [0; 16];
            let n = f.read(&mut head).unwrap_or(0);
            if f.rewind().is_err() {
                return;
            }
            match is_picture(&head[..n]) {
                true => d.picture(&mut f),
                false => d.music(&mut f),
            }
        }));
        d
    }

    fn picture(&mut self, f: &mut BufReader<Box<dyn ReadSeek>>) {
        use exif::{In, Tag, Value};
        let Ok(x) = exif::Reader::new().read_from_container(f) else { return };
        let text = |t: Tag| match x.get_field(t, In::PRIMARY).map(|f| &f.value) {
            Some(Value::Ascii(v)) => {
                let s = v.first().map(|s| String::from_utf8_lossy(s).into_owned());
                s.unwrap_or_default().trim_matches(['\0', ' ']).to_string()
            }
            _ => String::new(),
        };
        let number = |t: Tag| x.get_field(t, In::PRIMARY).and_then(|f| f.value.get_uint(0));
        let date = |t: Tag| jiff::civil::DateTime::strptime("%Y:%m:%d %H:%M:%S", text(t)).ok();
        self.taken = date(Tag::DateTimeOriginal)
            .or_else(|| date(Tag::DateTimeDigitized))
            .or_else(|| date(Tag::DateTime));
        // `Canon` and `Canon EOS 5D`.
        let (make, model) = (text(Tag::Make), text(Tag::Model));
        let named = model.to_lowercase().starts_with(&make.to_lowercase());
        self.camera = if named { model } else { format!("{make} {model}").trim().to_string() };
        let size = |w, h| Some([number(w)?, number(h)?]);
        self.size = size(Tag::PixelXDimension, Tag::PixelYDimension)
            .or_else(|| size(Tag::ImageWidth, Tag::ImageLength));
    }

    fn music(&mut self, f: &mut BufReader<Box<dyn ReadSeek>>) {
        let Some(t) = Probe::new(f).guess_file_type().ok().and_then(|p| p.read().ok()) else {
            return;
        };
        let Some(t) = t.primary_tag().or(t.first_tag()) else { return };
        let text = |s: Option<std::borrow::Cow<str>>| s.unwrap_or_default().trim().to_string();
        (self.artist, self.title, self.album) =
            (text(t.artist()), text(t.title()), text(t.album()));
        self.track = t.track();
        self.year = t.date().map(|d| d.year);
    }

    pub(crate) fn text(&self, f: Field, format: &str) -> String {
        let number = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
        match f {
            Field::Taken => self.taken.map(|t| t.strftime(format).to_string()).unwrap_or_default(),
            Field::Camera => self.camera.clone(),
            Field::Width => number(self.size.map(|s| s[0])),
            Field::Height => number(self.size.map(|s| s[1])),
            Field::Artist => self.artist.clone(),
            Field::Title => self.title.clone(),
            Field::Album => self.album.clone(),
            Field::Track => self.track.map(|n| format!("{n:02}")).unwrap_or_default(),
            Field::Year => number(self.year.map(u32::from)),
        }
        // A band called AC/DC must not end in another directory.
        .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "-")
    }
}

fn is_picture(head: &[u8]) -> bool {
    let is = |m: &[u8]| head.starts_with(m);
    is(b"\xff\xd8\xff")
        || is(b"II*\0")
        || is(b"MM\0*")
        || is(b"\x89PNG")
        || is(b"RIFF") && head.get(8..12) == Some(b"WEBP")
        || head.get(4..8) == Some(b"ftyp")
            && head
                .get(8..12)
                .is_some_and(|b| [&b"heic"[..], b"heix", b"mif1", b"avif"].contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Item, Spec};
    use uc_core::VfsPath;
    use uc_io::LocalVfs;

    /// A tiff with nothing but its description.
    fn photo() -> Vec<u8> {
        use exif::{Field, In, Tag, Value, experimental::Writer};
        let text = |t: Tag, s: &str| Field {
            tag: t,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![s.as_bytes().to_vec()]),
        };
        let fields = [
            text(Tag::Make, "Canon"),
            text(Tag::Model, "Canon EOS 5D"),
            text(Tag::DateTimeOriginal, "2020:09:13 12:26:40"),
            Field {
                tag: Tag::PixelXDimension,
                ifd_num: In::PRIMARY,
                value: Value::Long(vec![800]),
            },
            Field {
                tag: Tag::PixelYDimension,
                ifd_num: In::PRIMARY,
                value: Value::Long(vec![600]),
            },
        ];
        let mut w = Writer::new();
        fields.iter().for_each(|f| w.push_field(f));
        let mut out = Cursor::new(Vec::new());
        w.write(&mut out, false).unwrap();
        out.into_inner()
    }

    fn frame(id: &str, text: &str) -> Vec<u8> {
        let mut f = id.as_bytes().to_vec();
        f.extend((text.len() as u32 + 1).to_be_bytes());
        f.extend([0, 0, 0]);
        f.extend(text.as_bytes());
        f
    }

    #[test]
    fn photos_and_songs() {
        let d = tempfile::tempdir().unwrap();
        let entry = |n: &str, b: &[u8]| {
            let p = VfsPath::local(d.path().join(n));
            std::fs::write(p.as_local().unwrap(), b).unwrap();
            let m = LocalVfs.symlink_metadata(&p).unwrap();
            FileEntry::new(p, m)
        };
        let frames = [frame("TPE1", "AC/DC"), frame("TIT2", "Hells Bells"), frame("TRCK", "1/10")];
        let frames = frames.concat();
        let mut song = b"ID3\x03\0\0\0\0".to_vec();
        song.extend([(frames.len() >> 7) as u8, (frames.len() & 127) as u8]);
        song.extend(frames);
        // Two silent frames of MPEG 1 layer 3, 128 kbit/s, 44.1 kHz.
        for _ in 0..4 {
            song.extend([0xff, 0xfb, 0x90, 0x00]);
            song.extend([0; 413]);
        }
        let entries = [entry("p.jpg", &photo()), entry("s.mp3", &song), entry("n.txt", b"nothing")];
        let items: Vec<_> = entries
            .iter()
            .map(|e| Item { data: Data::read(&LocalVfs, e).unwrap(), ..Item::new(e) })
            .collect();
        let names = |mask: &str| {
            let s = Spec { name: mask.into(), ext: String::new(), ..Default::default() };
            assert_eq!(s.needs_data(), mask.contains('='));
            s.names(&items).unwrap()
        };
        assert_eq!(names("[=taken]x")[0], "2020-09-13x");
        assert_eq!(
            names("[=taken:YMD_hms] [=camera] [=width]x[=height]")[0],
            "20200913_122640 Canon EOS 5D 800x600"
        );
        assert_eq!(names("[=track] [=artist] - [U][=title]")[1], "01 AC-DC - HELLS BELLS");
        assert_eq!(names("[N][=title]")[2], "n");
        for bad in ["[=nothing]", "[=taken:x]", "[=title:Y]"] {
            assert!(
                Spec { name: bad.into(), ..Default::default() }.names(&items).is_err(),
                "{bad}"
            );
        }
    }
}
