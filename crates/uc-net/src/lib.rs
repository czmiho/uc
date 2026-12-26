//! Remote file systems: SFTP and SCP over SSH, FTP and FTPS, S3, WebDAV.
//!
//! The protocols are driven by one small tokio runtime; everything outside
//! sees only the blocking [`uc_core::Vfs`] trait.

mod ftp;
mod http;
mod known_hosts;
mod listing;
mod names;
mod prompt;
pub mod releases;
mod s3;
mod scp;
mod sftp;
mod sigv4;
mod ssh;
mod ssh_config;
mod tls;
mod webdav;

pub use prompt::{Ask, AskKind, Field, HostCheck, HostKind, Prompter};
pub use ssh::ssh_command;

use std::{future::Future, path::PathBuf, sync::Arc, sync::LazyLock, time::Duration};
use tokio::runtime::Runtime;
use uc_core::{Vfs, VfsError, VfsErrorKind, VfsPath, VfsRef, VfsResult};
use uc_vault::{Connection, Protocol};

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("uc-net")
        .enable_all()
        .build()
        .expect("cannot start network threads")
});

pub(crate) fn block<F: Future>(f: F) -> F::Output {
    RUNTIME.block_on(f)
}

#[derive(Debug, Clone)]
pub struct NetOptions {
    /// `~/.ssh/known_hosts`; accepted server keys are added here.
    pub known_hosts: Option<PathBuf>,
    /// `~/.ssh/config`
    pub ssh_config: Option<PathBuf>,
    /// Fingerprints of FTPS certificates the user accepted.
    pub trusted_certificates: Option<PathBuf>,
    pub timeout: Duration,
    pub keepalive: Duration,
}

impl Default for NetOptions {
    fn default() -> Self {
        let ssh = std::env::home_dir().map(|h| h.join(".ssh"));
        Self {
            known_hosts: ssh.as_ref().map(|s| s.join("known_hosts")),
            ssh_config: ssh.map(|s| s.join("config")),
            trusted_certificates: Some(uc_core::config::config_dir().join("certificates")),
            timeout: Duration::from_secs(20),
            keepalive: Duration::from_secs(15),
        }
    }
}

/// Rename over an existing file on a server that cannot do it in one step. The
/// old file waits under another name and gets its own back on failure.
pub(crate) fn rename_over(
    v: &dyn Vfs,
    from: &VfsPath,
    to: &VfsPath,
    rename: &dyn Fn(&VfsPath, &VfsPath) -> VfsResult<()>,
) -> VfsResult<()> {
    let Err(e) = rename(from, to) else { return Ok(()) };
    // Only when the target is what stands in the way.
    if e.kind == VfsErrorKind::Connection || !v.exists(to)? || !v.exists(from)? {
        return Err(e);
    }
    if v.symlink_metadata(to)?.is_dir() {
        return Err(VfsError::new(VfsErrorKind::IsADirectory, "is a directory").at(to));
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let old = to.parent().unwrap_or_else(|| v.root()).join(format!(".uc-part-old-{stamp:x}"));
    rename(to, &old)?;
    if let Err(mut e) = rename(from, to) {
        if rename(&old, to).is_err() {
            e.message = format!("{}; the old file is now called {old}", e.message);
        }
        return Err(e);
    }
    // The replacement is done; a leftover does no harm.
    let _ = v.remove_file(&old);
    Ok(())
}

/// Log in. Returns the file system and its starting directory. The connection
/// is renewed by itself when it is lost later.
pub fn connect(
    c: &Connection,
    options: &NetOptions,
    prompter: Arc<dyn Prompter>,
) -> VfsResult<(VfsRef, VfsPath)> {
    let start = |home: String| {
        VfsPath::posix(match c.remote_dir.as_str() {
            "" => home,
            d if d.starts_with('/') => d.into(),
            d => format!("{}/{}", home.trim_end_matches('/'), d.trim_start_matches("~/")),
        })
    };
    if c.jump.is_some() && !c.protocol.is_ssh() {
        // Connecting directly could reveal the password to a network the user
        // wanted to avoid.
        let what = format!("{} through an SSH jump host", c.protocol.name());
        return Err(VfsError::unsupported(&what).at(&c.host));
    }
    Ok(match c.protocol {
        Protocol::Sftp => {
            let (v, home) = sftp::SftpVfs::connect(c, options, prompter)?;
            (Arc::new(v), start(home))
        }
        Protocol::Scp => {
            let (v, home) = scp::ScpVfs::connect(c, options, prompter)?;
            (Arc::new(v), start(home))
        }
        Protocol::Ftp | Protocol::FtpsExplicit | Protocol::FtpsImplicit => {
            let (v, home) = ftp::FtpVfs::connect(c, options, prompter)?;
            (Arc::new(v), start(home))
        }
        Protocol::S3 | Protocol::S3Http => {
            let (v, home) = s3::S3Vfs::connect(c, options, prompter)?;
            (Arc::new(v), start(home))
        }
        Protocol::WebDav | Protocol::WebDavHttp => {
            let (v, home) = webdav::WebDavVfs::connect(c, options, prompter)?;
            (Arc::new(v), start(home))
        }
    })
}
