//! Directory tree made from the flat list of an archive.

use crate::names;
use std::collections::HashMap;
use uc_core::*;

/// Where the bytes of a file are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Data {
    None,
    /// Number of the entry in the archive.
    Entry(usize),
    /// Plain bytes in the source.
    Range(u64, u64),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub meta: FileMetadata,
    pub data: Data,
    /// `None` for a link whose target is stored as file data.
    pub link: Option<String>,
}

#[derive(Default)]
pub struct Tree {
    nodes: HashMap<String, Node>,
    children: HashMap<String, Vec<String>>,
    pub warnings: Vec<String>,
}

fn dir() -> Node {
    Node { meta: FileMetadata::new(FileKind::Dir, 0), data: Data::None, link: None }
}

impl Tree {
    pub fn new() -> Self {
        let mut t = Self::default();
        t.nodes.insert("/".into(), dir());
        t
    }

    pub fn key(name: &str) -> Option<String> {
        names::parts(name).map(|p| format!("/{}", p.join("/")))
    }

    /// Add an entry; directories on the way are created. A later entry of the
    /// same name replaces the earlier one, as when unpacking.
    pub fn insert(&mut self, name: &str, node: Node) {
        let Some(parts) = names::parts(name) else { return };
        if name.split('/').any(|p| p == "..") {
            self.warnings.push(format!("{name}: path leads out of the archive"));
        }
        let mut path = String::new();
        for p in &parts[..parts.len() - 1] {
            let parent = path.clone();
            path = format!("{path}/{p}");
            // A file "inside" a link or file: showing the parent as a real
            // directory means nothing is ever written through a link.
            match self.nodes.get_mut(&path) {
                Some(n) if n.meta.is_dir() => {}
                Some(n) => *n = dir(),
                None => self.link_in(&parent, p, &path, dir()),
            }
        }
        let last = &parts[parts.len() - 1];
        let full = format!("{path}/{last}");
        let has_children = self.children.contains_key(&full);
        match self.nodes.get_mut(&full) {
            Some(_) if has_children && !node.meta.is_dir() => {}
            Some(n) => {
                *n = Node { meta: FileMetadata { hidden: n.meta.hidden, ..node.meta }, ..node }
            }
            None => self.link_in(&path, last, &full, node),
        }
    }

    fn link_in(&mut self, parent: &str, name: &str, full: &str, mut node: Node) {
        // As everywhere else but on the disks of Windows.
        node.meta.hidden |= name.starts_with('.');
        let parent = if parent.is_empty() { "/" } else { parent };
        self.children.entry(parent.into()).or_default().push(name.into());
        self.nodes.insert(full.into(), node);
    }

    /// Hard links share the data of an earlier entry.
    pub fn insert_hard_link(&mut self, name: &str, target: &str) {
        match Self::key(target).and_then(|k| self.nodes.get(&k)).cloned() {
            Some(n) if !n.meta.is_dir() => self.insert(name, n),
            _ => self.warnings.push(format!("{name}: missing link target {target}")),
        }
    }

    /// Find out which links lead to directories.
    pub fn resolve_links(&mut self) {
        let links: Vec<String> =
            self.nodes.iter().filter(|(_, n)| n.link.is_some()).map(|(k, _)| k.clone()).collect();
        for k in links {
            let to_dir = self.follow(&k).is_some_and(|n| n.meta.is_dir());
            if let Some(n) = self.nodes.get_mut(&k) {
                n.meta.kind = FileKind::Symlink { to_dir };
            }
        }
    }

    pub fn get(&self, path: &VfsPath) -> VfsResult<&Node> {
        path.as_posix()
            .and_then(|p| self.nodes.get(p))
            .ok_or_else(|| VfsError::new(VfsErrorKind::NotFound, "not in the archive").at(path))
    }

    /// The node behind a chain of links, all within the archive.
    pub fn follow(&self, path: &str) -> Option<&Node> {
        self.real_path(path).and_then(|p| self.nodes.get(&p))
    }

    pub fn real_path(&self, path: &str) -> Option<String> {
        let mut todo: Vec<String> =
            path.split('/').rev().filter(|s| !s.is_empty()).map(Into::into).collect();
        let mut done: Vec<String> = Vec::new();
        let mut hops = 0;
        while let Some(p) = todo.pop() {
            match p.as_str() {
                "." => continue,
                ".." => {
                    done.pop();
                    continue;
                }
                _ => done.push(p),
            }
            let n = self.nodes.get(&format!("/{}", done.join("/")))?;
            if let Some(l) = &n.link {
                hops += 1;
                if hops > 40 || l.starts_with('/') {
                    return None;
                }
                done.pop();
                todo.extend(l.split('/').rev().filter(|s| !s.is_empty()).map(Into::into));
            }
        }
        Some(format!("/{}", done.join("/")))
    }

    pub fn list(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        let real = path.as_posix().and_then(|p| self.real_path(p));
        let real = real
            .ok_or_else(|| VfsError::new(VfsErrorKind::NotFound, "not in the archive").at(path))?;
        if !self.get(&VfsPath::Posix(real.clone()))?.meta.is_dir() {
            return Err(VfsError::new(VfsErrorKind::NotADirectory, "not a directory").at(path));
        }
        let base = real.trim_end_matches('/');
        let names = self.children.get(&real).map_or(&[][..], |v| v);
        Ok(names
            .iter()
            .filter_map(|n| {
                let node = self.nodes.get(&format!("{base}/{n}"))?;
                Some(FileEntry::new(path.join(n), node.meta.clone()))
            })
            .collect())
    }

    pub fn files(&self) -> impl Iterator<Item = (&String, &Node)> {
        self.nodes.iter()
    }
}
