//! Remote file systems: SFTP and SCP over SSH, FTP and FTPS, S3, WebDAV,
//! Google Drive and OneDrive.
//!
//! The protocols are driven by one small tokio runtime; everything outside
//! sees only the blocking [`uc_core::Vfs`] trait.

mod cloud;
mod ftp;
mod gdrive;
mod http;
mod known_hosts;
mod listing;
mod names;
mod oauth;
mod onedrive;
mod prompt;
pub mod releases;
mod s3;
mod scp;
mod sftp;
mod sigv4;
mod ssh;
mod ssh_config;
mod tls;
mod way;
mod webdav;

pub use prompt::{Ask, AskKind, Browse, Field, HostCheck, HostKind, Prompter};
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

pub(crate) fn spawn(f: impl Future<Output = ()> + Send + 'static) {
    RUNTIME.spawn(f);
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
    /// The browser shows it after signing in to a cloud.
    pub signed_in: String,
    /// For tests: this server stands for all servers of the clouds.
    pub cloud_server: Option<String>,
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
            signed_in: "You are signed in. This page can be closed.".into(),
            cloud_server: None,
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
    // Documents of Google cannot be without their extension.
    let name = to.file_name().unwrap_or_default();
    let ext = match uc_core::vfs::split_extension(&name.to_string_lossy()).1 {
        e if e.is_empty() => e,
        e => format!(".{e}"),
    };
    let dir = to.parent().unwrap_or_else(|| v.root());
    let old = dir.join(format!(".uc-part-old-{stamp:x}{ext}"));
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
    let mut with_login;
    let mut c = c;
    if let Some(p) = c.proxy.as_ref().filter(|p| !p.user.is_empty() && p.password.is_empty()) {
        let ask = Ask {
            kind: AskKind::Password,
            target: format!("{}@{}:{}", p.user, p.host, p.port()),
            fields: vec![Field { label: "Password".into(), echo: false }],
            retry: false,
        };
        let a = prompter.ask(&ask).ok_or_else(VfsError::cancelled)?;
        with_login = c.clone();
        if let Some(p) = &mut with_login.proxy {
            p.password = a.into_iter().next().unwrap_or_default();
        }
        c = &with_login;
    }
    let start = |home: String| {
        VfsPath::posix(match c.remote_dir.as_str() {
            "" | "~" => home,
            d if d.starts_with('/') => d.into(),
            d => format!("{}/{}", home.trim_end_matches('/'), d.trim_start_matches("~/")),
        })
    };
    if c.jump.is_some() && !c.protocol.is_ssh() && !c.protocol.is_ftp() {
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
        Protocol::GoogleDrive => {
            (Arc::new(gdrive::DriveVfs::connect(c, options, prompter)?), start("/".into()))
        }
        Protocol::OneDrive => {
            (Arc::new(onedrive::OneDriveVfs::connect(c, options, prompter)?), start("/".into()))
        }
    })
}
