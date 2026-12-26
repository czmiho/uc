use crate::{Duplicates, Hit};
use std::{collections::HashMap, hash::Hash, io::Read};
use uc_core::{VfsResult, text::fold};

const EDGE: u64 = 4096;

/// Keep only hits that have a twin, grouped and numbered. Content is compared
/// in two steps: a hash of the first and last 4 KB sorts out most candidates,
/// then BLAKE3 over the whole file decides.
pub fn find_duplicates(
    hits: Vec<Hit>,
    d: Duplicates,
    check: &dyn Fn() -> VfsResult<()>,
) -> VfsResult<Vec<Hit>> {
    let mut groups = vec![hits];
    if d.same_name {
        groups = split(groups, |h| Ok(Some(fold(&h.entry.name.to_string_lossy()))))?;
    }
    if d.same_size || d.same_content {
        groups = split(groups, |h| Ok(Some(h.entry.meta.size)))?;
    }
    if d.same_content {
        // Getting to the end of a packed file takes unpacking all of it. The
        // same part has to be read from all, or twins would not match.
        let seekable = groups.iter().flatten().all(|h| {
            let c = h.vfs.capabilities();
            c.random_access || c.read_from
        });
        let part = if seekable { Part::Ends } else { Part::Head };
        groups = split(groups, |h| hashed(h, part, check))?;
        groups = split(groups, |h| {
            // The first step already covered small files completely.
            if h.entry.meta.size <= 2 * EDGE {
                Ok(Some([0; 32]))
            } else {
                hashed(h, Part::All, check)
            }
        })?;
    }
    let mut out = Vec::new();
    for (i, g) in groups.into_iter().enumerate() {
        out.extend(g.into_iter().map(|h| Hit { group: Some(i as u32 + 1), ..h }));
    }
    Ok(out)
}

/// `None` as a key drops the file (unreadable).
fn split<K: Hash + Eq>(
    groups: Vec<Vec<Hit>>,
    mut key: impl FnMut(&Hit) -> VfsResult<Option<K>>,
) -> VfsResult<Vec<Vec<Hit>>> {
    let mut out = Vec::new();
    for g in groups {
        // Order of first appearance keeps the result stable.
        let mut index: HashMap<K, usize> = HashMap::new();
        let mut parts: Vec<Vec<Hit>> = Vec::new();
        for h in g {
            if let Some(k) = key(&h)? {
                let i = *index.entry(k).or_insert_with(|| {
                    parts.push(Vec::new());
                    parts.len() - 1
                });
                parts[i].push(h);
            }
        }
        out.extend(parts.into_iter().filter(|p| p.len() > 1));
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Head,
    Ends,
    All,
}

fn hashed(h: &Hit, part: Part, check: &dyn Fn() -> VfsResult<()>) -> VfsResult<Option<[u8; 32]>> {
    check()?;
    let size = h.entry.meta.size;
    let run = || -> VfsResult<[u8; 32]> {
        let mut hash = blake3::Hasher::new();
        let mut buf = vec![0; 128 * 1024];
        let mut feed = |mut r: Box<dyn Read + Send>, mut left: u64| -> VfsResult<()> {
            while left > 0 {
                check()?;
                let n = r.read(&mut buf[..left.min(128 * 1024) as usize])?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n]);
                left -= n as u64;
            }
            Ok(())
        };
        let p = &h.entry.path;
        if part == Part::All || size <= 2 * EDGE {
            feed(h.vfs.open_read(p, 0)?, u64::MAX)?;
        } else {
            feed(h.vfs.open_read(p, 0)?, EDGE)?;
            if part == Part::Ends {
                feed(h.vfs.open_read(p, size - EDGE)?, EDGE)?;
            }
        }
        Ok(*hash.finalize().as_bytes())
    };
    match run() {
        Ok(h) => Ok(Some(h)),
        Err(e) if e.is_cancelled() => Err(e),
        Err(_) => Ok(None),
    }
}
