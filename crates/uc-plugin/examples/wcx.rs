//! Tries a plugin from the command line:
//! `wcx [--wine DIR] HOST PLUGIN list|test|extract ARCHIVE [DIR]`

use std::{path::PathBuf, time::Instant};

use uc_plugin::{Host, HostCommand};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let wine = (args.first().is_some_and(|a| a.as_os_str() == "--wine") && args.len() > 1)
        .then(|| args.drain(..2).nth(1).unwrap());
    let [program, plugin, what, archive, rest @ ..] = &args[..] else {
        return Err("wcx [--wine DIR] HOST PLUGIN list|test|extract ARCHIVE [DIR]".into());
    };
    let t = Instant::now();
    let mut h = Host::start(&HostCommand { program: program.clone(), wine })?;
    eprintln!("start {:?}, {} bits", t.elapsed(), h.bits);
    let ini = std::env::temp_dir().join("uc-wcx.ini");
    let p = h.load(plugin, &ini, &mut || true)?;
    eprintln!("load {:?}, {p:?}", t.elapsed());
    let t = Instant::now();
    let entries = h.list(archive, &mut || true)?;
    eprintln!("{} entries in {:?}", entries.len(), t.elapsed());
    if what.as_os_str() == "list" {
        for e in &entries {
            println!("{:>12} {:#06x} {}", e.size, e.attributes, e.name);
        }
        return Ok(());
    }
    let to = match (what.to_str(), rest) {
        (Some("test"), []) => None,
        (Some("extract"), [dir]) => Some(dir),
        _ => return Err("test takes no directory, extract needs one".into()),
    };
    // Files are only numbered here: names from an archive must not decide
    // where something gets written.
    let items: Vec<_> = entries
        .iter()
        .filter(|e| e.attributes & 0x10 == 0)
        .map(|e| (e.index, to.map(|d| d.join(e.index.to_string()))))
        .collect();
    let t = Instant::now();
    let results = h.extract(archive, &items, &mut |_| true)?;
    let bad: Vec<_> = results.iter().filter(|r| r.1 != 0).collect();
    eprintln!("{} files in {:?}, errors {bad:?}", results.len(), t.elapsed());
    Ok(())
}
