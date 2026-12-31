use super::Program;
use std::{io, path::Path};

#[derive(Debug, Clone)]
pub enum Start {}

pub fn choose(file: &Path, failed: super::Report) -> Option<io::Result<()>> {
    Some(crate::platform::open_with(file, failed))
}

pub fn for_file(_: &Path) -> Vec<Program> {
    Vec::new()
}

pub fn open(p: &Start, _: &Path, _: &str) -> io::Result<()> {
    match *p {}
}
