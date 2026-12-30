//! Signing in to a cloud with a browser: OAuth 2 with PKCE, where the service
//! sends the browser back to a port of this computer.

use crate::{
    Browse, Prompter,
    http::{Data, Http, REPEAT, encode},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use percent_encoding::percent_decode_str;
use ring::{digest, rand::SystemRandom};
use serde_json::Value;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
};
use uc_core::{VfsError, VfsErrorKind as Kind, VfsResult};
use uc_vault::Secret;

/// Where the user signs in, and for what.
pub struct Service {
    pub authorize: String,
    pub token: String,
    pub scope: &'static str,
    /// The part of `scope` without which nothing works.
    pub needed: &'static str,
    /// The name of this computer that the service accepts.
    pub here: &'static str,
    pub extra: &'static [(&'static str, &'static str)],
}

struct Access {
    token: Secret,
    until: Instant,
}

pub struct Tokens {
    service: Service,
    client: String,
    client_secret: Secret,
    refresh: Mutex<Secret>,
    /// All that this session has had, to tell whether what is stored is ours.
    earlier: Mutex<Vec<Secret>>,
    /// Locked while it is renewed, so that this happens only once.
    access: tokio::sync::Mutex<Option<Access>>,
    prompter: Arc<dyn Prompter>,
}

fn form(fields: &[(&str, &str)]) -> String {
    let pair = |(k, v): &(&str, &str)| format!("{k}={}", encode(v.as_bytes(), false));
    fields.iter().map(pair).collect::<Vec<_>>().join("&")
}

fn random() -> VfsResult<String> {
    let b: [u8; 32] = ring::rand::generate(&SystemRandom::new())
        .map_err(|_| VfsError::io("no random numbers"))?
        .expose();
    Ok(URL_SAFE_NO_PAD.encode(b))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()))
}

impl Tokens {
    pub fn new(
        service: Service,
        client: &str,
        client_secret: &Secret,
        refresh: &Secret,
        prompter: Arc<dyn Prompter>,
    ) -> Self {
        Self {
            service,
            client: client.trim().into(),
            client_secret: client_secret.clone(),
            refresh: Mutex::new(refresh.clone()),
            earlier: Mutex::new(vec![refresh.clone()]),
            access: tokio::sync::Mutex::default(),
            prompter,
        }
    }

    /// Tell the user interface whose token it is.
    pub fn keep(&self, account: &str) {
        let (new, mut earlier) = (self.refresh.lock().clone(), self.earlier.lock());
        self.prompter.keep(&earlier, &new, account);
        // Later an empty place means that the user has signed out.
        earlier.retain(|t| !t.is_empty() && *t != new);
        earlier.push(new);
    }

    /// For the next request. `refused` is the one that the service did not
    /// like any more.
    pub async fn access(&self, http: &Http, refused: Option<&Secret>) -> VfsResult<Secret> {
        let mut access = self.access.lock().await;
        if let Some(a) = &*access
            && a.until > Instant::now()
            && refused != Some(&a.token)
        {
            return Ok(a.token.clone());
        }
        let refresh = self.refresh.lock().clone();
        if refresh.is_empty() {
            return Err(VfsError::new(Kind::Auth, "not signed in"));
        }
        let fields = [("grant_type", "refresh_token"), ("refresh_token", refresh.expose())];
        let new = self.ask(http, &fields).await?;
        let token = new.token.clone();
        *access = Some(new);
        // The old one may stop working once there is another.
        if *self.refresh.lock() != refresh {
            self.keep("");
        }
        Ok(token)
    }

    async fn ask(&self, http: &Http, fields: &[(&str, &str)]) -> VfsResult<Access> {
        let mut all = vec![("client_id", self.client.as_str())];
        if !self.client_secret.is_empty() {
            all.push(("client_secret", self.client_secret.expose()));
        }
        all.extend(fields);
        let body = bytes::Bytes::from(form(&all));
        let make = || {
            let r = http.client.post(&self.service.token);
            let r = r.header("content-type", "application/x-www-form-urlencoded");
            Ok((r, Data::Bytes(body.clone())))
        };
        let r = http.send(REPEAT, make).await?;
        let status = r.status();
        let v: Value = serde_json::from_slice(&http.text(r).await?).unwrap_or_default();
        let text = |k: &str| v[k].as_str().unwrap_or_default();
        if !status.is_success() || text("access_token").is_empty() {
            let kind = match text("error") {
                "invalid_grant" | "interaction_required" => Kind::Auth,
                _ => Kind::Io,
            };
            // Microsoft adds numbers for its support on further lines.
            let said = text("error_description").lines().next().unwrap_or_default();
            let m = match (said, text("error")) {
                ("", "") => format!("the server says {status}"),
                ("", e) => e.into(),
                (said, _) => said.into(),
            };
            return Err(VfsError::new(kind, m));
        }
        // Google lets the user leave out a part of what was asked for.
        let granted = text("scope");
        if !granted.is_empty() && !granted.split(' ').any(|s| s.ends_with(self.service.needed)) {
            let m = "access to the files was not allowed when signing in";
            return Err(VfsError::new(Kind::PermissionDenied, m));
        }
        if !text("refresh_token").is_empty() {
            *self.refresh.lock() = Secret::new(text("refresh_token"));
        }
        let seconds = v["expires_in"].as_u64().unwrap_or(3600);
        Ok(Access {
            token: Secret::new(text("access_token")),
            until: Instant::now() + Duration::from_secs(seconds.saturating_sub(60)),
        })
    }

    /// Returns when the user has finished in the browser.
    pub async fn sign_in(&self, http: &Http, account: &str, page: &str) -> VfsResult<()> {
        let bad = |e: std::io::Error| VfsError::io(format!("waiting for the browser: {e}"));
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(bad)?;
        let port = listener.local_addr().map_err(bad)?.port();
        // `localhost` may mean either. Without this the browser tries the other.
        let six = TcpListener::bind(("::1", port)).await.ok();
        let back = format!("http://{}:{port}", self.service.here);
        let (state, verifier) = (random()?, random()?);
        let hash = challenge(&verifier);
        let mut fields = vec![
            ("client_id", self.client.as_str()),
            ("redirect_uri", &back),
            ("response_type", "code"),
            ("scope", self.service.scope),
            ("state", &state),
            ("code_challenge", &hash),
            ("code_challenge_method", "S256"),
        ];
        fields.extend(self.service.extra);
        if !account.is_empty() {
            fields.push(("login_hint", account));
        }
        let url = format!("{}?{}", self.service.authorize, form(&fields));
        // Dropped at the end, which closes the dialog.
        let (_over, done) = oneshot::channel();
        let (cancel, cancelled) = oneshot::channel();
        self.prompter.browse(Browse { url, done, cancel });
        let code = tokio::select! {
            _ = cancelled => return Err(VfsError::cancelled()),
            r = wait(listener, six, &state, page) => r?,
        };
        let fields = [
            ("grant_type", "authorization_code"),
            ("code", code.expose()),
            ("redirect_uri", &back),
            ("code_verifier", &verifier),
        ];
        let access = self.ask(http, &fields).await?;
        *self.access.lock().await = Some(access);
        Ok(())
    }
}

/// The browser may open connections that it never uses.
async fn wait(
    four: TcpListener,
    six: Option<TcpListener>,
    state: &str,
    page: &str,
) -> VfsResult<Secret> {
    let (tx, mut rx) = mpsc::channel(1);
    loop {
        let other = async {
            match &six {
                Some(l) => l.accept().await,
                None => std::future::pending().await,
            }
        };
        let accepted = tokio::select! {
            r = rx.recv() => return r.unwrap_or_else(|| Err(VfsError::cancelled())),
            r = four.accept() => r,
            r = other => r,
        };
        match accepted {
            Ok((s, _)) => {
                let (tx, state, page) = (tx.clone(), state.to_string(), page.to_string());
                tokio::spawn(async move {
                    let served = serve(s, &state, &page);
                    if let Ok(Some(r)) = tokio::time::timeout(Duration::from_secs(30), served).await
                    {
                        let _ = tx.send(r).await;
                    }
                });
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// The answer that came with this request, if it is the right one.
async fn serve(mut s: TcpStream, state: &str, page: &str) -> Option<VfsResult<Secret>> {
    let mut b = Vec::new();
    while !b.windows(4).any(|w| w == b"\r\n\r\n") {
        if b.len() > 32 << 10 || s.read_buf(&mut b).await.ok()? == 0 {
            return None;
        }
    }
    let r = answer(&String::from_utf8_lossy(&b), state);
    let (status, text) = match &r {
        None => ("404 Not Found", "Not found."),
        Some(Ok(_)) => ("200 OK", page),
        Some(Err(e)) => ("200 OK", e.message.as_str()),
    };
    let body = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Ultimate Commander</title>\
         </head><body style=\"font:18px sans-serif;margin:4em auto;max-width:32em\">\
         <h1>Ultimate Commander</h1><p>{}</p></body></html>",
        crate::http::escape(text)
    );
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\n\
         cache-control: no-store\r\nreferrer-policy: no-referrer\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(format!("{head}{body}").as_bytes()).await;
    let _ = s.shutdown().await;
    r
}

/// Only an answer with our `state` counts: any page in the browser can send
/// something to this port.
fn answer(request: &str, state: &str) -> Option<VfsResult<Secret>> {
    let target = request.strip_prefix("GET ")?.split(' ').next()?;
    let (_, query) = target.split_once('?')?;
    let get = |name: &str| {
        let v = query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('='));
        let v = v.unwrap_or_default().replace('+', " ");
        percent_decode_str(&v).decode_utf8_lossy().into_owned()
    };
    if get("state") != state {
        return None;
    }
    if !get("code").is_empty() {
        return Some(Ok(Secret::new(get("code"))));
    }
    let said = [get("error_description"), get("error")].into_iter().find(|s| !s.is_empty())?;
    let said = said.lines().next().unwrap_or_default().to_string();
    Some(Err(VfsError::new(Kind::PermissionDenied, said)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_of_the_browser() {
        let code = |r: &str| answer(r, "s1").map(|r| r.map(|s| s.expose().to_string()));
        assert_eq!(code("GET /?state=s1&code=4%2Fab HTTP/1.1\r\n"), Some(Ok("4/ab".into())));
        assert_eq!(code("GET /?code=x&state=s2 HTTP/1.1\r\n"), None);
        assert_eq!(code("GET /?code=x HTTP/1.1\r\n"), None);
        assert_eq!(code("GET /favicon.ico HTTP/1.1\r\n"), None);
        assert_eq!(code("POST /?code=x&state=s1 HTTP/1.1\r\n"), None);
        let e = code("GET /?error=access_denied&error_description=He+said%20no&state=s1 HTTP/1.1");
        assert_eq!(e.unwrap().unwrap_err().message, "He said no");
    }

    /// The example of RFC 7636.
    #[test]
    fn proof_of_the_same_program() {
        let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(challenge(v), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_ne!(random().unwrap(), random().unwrap());
    }
}
