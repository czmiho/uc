//! Versions published on GitHub, to tell the user about a new one. Nothing is
//! downloaded, and the request says nothing about this computer.

use crate::{block, http, tls};
use reqwest::{Client, header::ACCEPT, redirect};
use semver::Version;
use serde::Deserialize;
use std::time::Duration;
use uc_core::{VfsError, VfsErrorKind, VfsResult};

/// Much more than the notes of a hundred versions.
const MOST: usize = 8 << 20;

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: Version,
    /// `2027-01-10`
    pub date: String,
    /// What has changed, in Markdown.
    pub notes: String,
}

#[derive(Deserialize)]
struct Published {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
    body: Option<String>,
}

/// Versions of `owner/name` above the installed one, the newest first.
pub fn newer(repository: &str, installed: &str) -> VfsResult<Vec<Release>> {
    // The hundred newest ones; there are no more on one page.
    let url = format!("https://api.github.com/repos/{repository}/releases?per_page=100");
    select(&get(&url)?, installed)
}

fn get(url: &str) -> VfsResult<Vec<u8>> {
    let client = Client::builder()
        .use_preconfigured_tls(tls::strict()?)
        .https_only(true)
        .http1_only()
        // GitHub wants one.
        .user_agent("UltimateCommander")
        // A repository that was renamed.
        .redirect(redirect::Policy::limited(3))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| http::error(&e))?;
    block(async {
        let request = client.get(url).header(ACCEPT, "application/vnd.github+json");
        let mut r = request.send().await.map_err(|e| http::error(&e))?;
        if !r.status().is_success() {
            let what = format!("GitHub: {}", r.status());
            return Err(VfsError::new(VfsErrorKind::Connection, what));
        }
        let mut all = Vec::new();
        while let Some(part) = r.chunk().await.map_err(|e| http::error(&e))? {
            all.extend_from_slice(&part);
            if all.len() > MOST {
                return Err(VfsError::io("GitHub: the answer is too long"));
            }
        }
        Ok(all)
    })
}

fn select(json: &[u8], installed: &str) -> VfsResult<Vec<Release>> {
    let bad = |e: &dyn std::fmt::Display| VfsError::io(format!("GitHub: {e}"));
    let installed = Version::parse(installed).map_err(|e| bad(&e))?;
    let all: Vec<Published> = serde_json::from_slice(json).map_err(|e| bad(&e))?;
    let mut newer: Vec<_> = all
        .into_iter()
        .filter(|p| !p.draft && !p.prerelease)
        .filter_map(|p| {
            // Other tags do not name versions.
            let version = Version::parse(p.tag_name.trim_start_matches('v')).ok()?;
            let date = p.published_at.unwrap_or_default().chars().take(10).collect();
            let notes = p.body.unwrap_or_default().trim().replace("\r\n", "\n");
            Some(Release { version, date, notes })
        })
        .filter(|r| r.version > installed)
        .collect();
    newer.sort_by(|a, b| b.version.cmp(&a.version));
    Ok(newer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn between_the_installed_and_the_newest() {
        let one = |tag: &str, draft: bool, prerelease: bool| {
            format!(
                r#"{{"tag_name":"{tag}","draft":{draft},"prerelease":{prerelease},"id":1,
                "published_at":"2027-01-10T08:00:00Z","body":"* {tag}\r\n* more\r\n"}}"#
            )
        };
        let all = [
            one("v0.9.1", false, false),
            one("v0.10.0", false, false),
            one("v0.11.0", true, false),
            one("v0.12.0-beta.1", false, true),
            one("nightly", false, false),
            one("0.9.0", false, false),
            one("v0.2.0", false, false),
        ];
        let all = format!("[{}]", all.join(","));
        let found = select(all.as_bytes(), "0.9.0").unwrap();
        let versions: Vec<_> = found.iter().map(|r| r.version.to_string()).collect();
        assert_eq!(versions, ["0.10.0", "0.9.1"]);
        assert_eq!(found[0].date, "2027-01-10");
        assert_eq!(found[0].notes, "* v0.10.0\n* more");
        assert!(select(all.as_bytes(), "0.10.0").unwrap().is_empty());
        // Not published yet, and without any notes.
        let bare = br#"[{"tag_name":"v1.0.0","draft":false,"prerelease":false,
            "published_at":null,"body":null}]"#;
        assert_eq!(select(bare, "0.1.0").unwrap()[0].notes, "");
        assert!(select(br#"{"message":"Not Found"}"#, "0.1.0").is_err());
    }

    /// Someone else in the way of the connection must not get through, not
    /// even with a question to the user.
    #[test]
    fn unknown_certificate_is_refused() {
        use std::{io::Write, net::TcpListener, sync::Arc};
        let k = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let key = rustls::pki_types::PrivateKeyDer::try_from(k.signing_key.serialize_der());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![k.cert.der().clone()], key.unwrap())
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let mut c = rustls::ServerConnection::new(Arc::new(config.clone())).unwrap();
                let mut s = rustls::Stream::new(&mut c, &mut s);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]");
            }
        });
        let e = get(&format!("https://localhost:{port}/")).unwrap_err();
        assert!(e.message.contains("certificate"), "{e}");
    }

    #[test]
    fn nothing_is_sent_without_encryption() {
        use std::{io::Write, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, asked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let _ = tx.send(());
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]");
            }
        });
        assert!(get(&format!("http://127.0.0.1:{port}/")).is_err());
        assert!(asked.try_recv().is_err());
    }

    #[test]
    #[ignore = "asks GitHub"]
    fn asks_github() {
        let found = newer("czmiho/uc", "0.0.9").unwrap();
        assert_eq!(found.last().unwrap().version, Version::new(0, 1, 0));
        assert!(found.iter().all(|r| r.date.len() == 10));
    }
}
