//! Compression of single streams, shared by `.gz` files and compressed tars.

use std::{
    io::{self, BufReader, Read, Write},
    num::NonZeroU64,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

pub type BoxRead = Box<dyn Read + Send>;

impl Codec {
    pub const ALL: [Self; 4] = [Self::Gzip, Self::Bzip2, Self::Xz, Self::Zstd];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Gzip => "gz",
            Self::Bzip2 => "bz2",
            Self::Xz => "xz",
            Self::Zstd => "zst",
        }
    }

    pub fn from_magic(h: &[u8]) -> Option<Self> {
        if h.starts_with(b"\x1f\x8b") {
            Some(Self::Gzip)
        } else if h.starts_with(b"BZh") {
            Some(Self::Bzip2)
        } else if h.starts_with(b"\xfd7zXZ\0") {
            Some(Self::Xz)
        } else if h.starts_with(b"\x28\xb5\x2f\xfd") {
            Some(Self::Zstd)
        } else {
            None
        }
    }

    /// Files made of several concatenated streams are read to the end.
    pub fn decoder(self, r: impl Read + Send + 'static) -> io::Result<BoxRead> {
        let r = BufReader::with_capacity(256 << 10, r);
        Ok(match self {
            Self::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(r)),
            Self::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(r)),
            Self::Xz => Box::new(lzma_rust2::XzReader::new(r, true)),
            Self::Zstd => {
                let mut d = zstd::Decoder::with_buffer(r)?;
                // Accept what `zstd --long` produces.
                d.window_log_max(31)?;
                Box::new(d)
            }
        })
    }

    /// `level` goes from 1 (fast) to 9 (small) for every codec.
    pub fn encoder<'a, W: Write + 'a>(self, w: W, level: u32) -> io::Result<Encoder<'a, W>> {
        let level = level.clamp(1, 9);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16) as u32;
        Ok(match self {
            Self::Gzip => {
                Encoder::Gzip(flate2::write::GzEncoder::new(w, flate2::Compression::new(level)))
            }
            Self::Bzip2 => {
                Encoder::Bzip2(bzip2::write::BzEncoder::new(w, bzip2::Compression::new(level)))
            }
            Self::Xz => {
                let mut o = lzma_rust2::XzOptions::with_preset(level);
                // Blocks are what lets several threads work.
                o.set_block_size(NonZeroU64::new(
                    (o.lzma_options.dict_size as u64 * 3).max(4 << 20),
                ));
                Encoder::Xz(Box::new(lzma_rust2::XzWriterMt::new(w, o, threads)?))
            }
            Self::Zstd => {
                const LEVELS: [i32; 9] = [1, 2, 3, 6, 9, 12, 15, 17, 19];
                let mut e = zstd::Encoder::new(w, LEVELS[level as usize - 1])?;
                e.multithread(threads)?;
                e.include_checksum(true)?;
                Encoder::Zstd(e)
            }
        })
    }
}

pub enum Encoder<'a, W: Write> {
    Gzip(flate2::write::GzEncoder<W>),
    Bzip2(bzip2::write::BzEncoder<W>),
    Xz(Box<lzma_rust2::XzWriterMt<W>>),
    Zstd(zstd::Encoder<'a, W>),
}

impl<W: Write> Encoder<'_, W> {
    /// Without this the end of the stream is missing.
    pub fn finish(self) -> io::Result<W> {
        match self {
            Self::Gzip(e) => e.finish(),
            Self::Bzip2(e) => e.finish(),
            Self::Xz(e) => Ok(e.finish()?),
            Self::Zstd(e) => e.finish(),
        }
    }
}

impl<W: Write> Write for Encoder<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Self::Gzip(e) => e.write(b),
            Self::Bzip2(e) => e.write(b),
            Self::Xz(e) => e.write(b),
            Self::Zstd(e) => e.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        // Flushing a compressor ends its block and only costs space.
        Ok(())
    }
}

/// How a tar without any files begins. Something else may as well, so the name
/// has to tell, too.
pub fn is_empty_tar(head: &[u8]) -> bool {
    head.len() >= 512 && head.iter().all(|b| *b == 0)
}

/// A valid tar header checksum; also recognises tars older than `ustar`.
pub fn is_tar(head: &[u8]) -> bool {
    let Some(h) = head.get(..512) else { return false };
    let text = String::from_utf8_lossy(&h[148..156]);
    let Ok(want) = u32::from_str_radix(text.trim_matches([' ', '\0']), 8) else { return false };
    let sum: u32 = h
        .iter()
        .enumerate()
        .map(|(i, b)| if (148..156).contains(&i) { 32 } else { *b as u32 })
        .sum();
    // Some programs leave out the name of headers with more about the next file.
    sum == want && (h[0] != 0 || matches!(h[156], b'x' | b'g'))
}
