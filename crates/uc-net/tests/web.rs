//! WebDAV and S3 against servers that behave badly in one chosen way. How they
//! behave otherwise is tested with real ones, see `live.rs`.

mod common;
use common::*;
use md5::{Digest, Md5};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uc_core::{CreateOptions, VfsError, VfsErrorKind as K, VfsPath, VfsRef, VfsWrite};
use uc_net::connect;
use uc_vault::{Connection, Protocol, Secret};

struct Request {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

/// Status, headers and body. Without it the connection is lost.
type Reply = Option<(u16, String, Vec<u8>)>;

/// Returns the port.
fn serve(answer: impl FnMut(&Request) -> Reply + Send + 'static) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let answer = Arc::new(Mutex::new(answer));
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let answer = answer.clone();
            std::thread::spawn(move || talk(&c, &answer));
        }
    });
    port
}

fn talk(s: &TcpStream, answer: &Mutex<impl FnMut(&Request) -> Reply>) -> Option<()> {
    let mut input = BufReader::new(s);
    loop {
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            if input.read_line(&mut line).ok()? == 0 {
                return None;
            }
            match line.trim_end() {
                "" => break,
                l => lines.push(l.to_string()),
            }
        }
        let mut words = lines[0].split(' ');
        let (method, target) = (words.next()?.into(), words.next()?.into());
        let headers: BTreeMap<_, _> = lines[1..]
            .iter()
            .filter_map(|l| l.split_once(": "))
            .map(|(k, v)| (k.to_lowercase(), v.to_string()))
            .collect();
        let mut body = vec![0; headers.get("content-length").map_or(0, |n| n.parse().unwrap())];
        input.read_exact(&mut body).ok()?;
        let r = Request { method, target, headers, body };
        let (status, headers, body) = answer.lock().unwrap()(&r)?;
        let mut out = format!("HTTP/1.1 {status} X\r\n{headers}");
        // An answer to HEAD tells the length of what it leaves out.
        if r.method != "HEAD" {
            out += &format!("content-length: {}\r\n", body.len());
        }
        let mut s = s;
        s.write_all(format!("{out}\r\n").as_bytes()).ok()?;
        if r.method != "HEAD" {
            s.write_all(&body).ok()?;
        }
    }
}

fn open(protocol: Protocol, port: u16, location: &str) -> VfsRef {
    let c = Connection {
        protocol,
        host: "127.0.0.1".into(),
        port,
        user: "joe".into(),
        password: Secret::new("pw"),
        location: location.into(),
        ..Default::default()
    };
    connect(&c, &options("/none".as_ref()), Script::new(false, &[])).unwrap().0
}

fn store(v: &VfsRef, name: &str, data: &[u8]) -> uc_core::VfsResult<()> {
    let o = CreateOptions { size_hint: Some(data.len() as u64), ..Default::default() };
    let mut w: Box<dyn VfsWrite> = v.create(&VfsPath::posix(format!("/{name}")), o)?;
    w.write_all(data)?;
    w.finish()
}

fn item(href: &str, size: Option<usize>) -> Reply {
    let kind = match size {
        Some(n) => format!("<d:resourcetype/><d:getcontentlength>{n}</d:getcontentlength>"),
        None => "<d:resourcetype><d:collection/></d:resourcetype>".into(),
    };
    let x = format!(
        "<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"o\"><d:response><d:href>{href}</d:href>\
         <d:propstat><d:prop>{kind}<oc:fileid>1</oc:fileid></d:prop>\
         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"
    );
    Some((207, String::new(), x.into_bytes()))
}

/// Something in front of Nextcloud gives up while the parts are being put
/// together.
#[test]
fn a_slow_nextcloud_is_waited_for() {
    const FILES: &str = "/remote.php/dav/files/joe";
    // 1: the server fails and nothing is ever ready. 2: it has not heard of the
    // first wish to put the parts together.
    for case in 0..3 {
        let fails = case == 1;
        let mut wishes = 0;
        // Data, whether they are being put together, questions about the parts.
        let mut state = (Vec::new(), false, 0);
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        let port = serve(move |r| {
            let (data, joining, asked) = &mut state;
            l.lock().unwrap().push(r.method.clone());
            let parts = r.target.starts_with("/remote.php/dav/uploads/joe/uc-");
            let none = |status| Some((status, String::new(), Vec::new()));
            match r.method.as_str() {
                "PROPFIND" if parts => {
                    *asked += 1;
                    if case == 2 {
                        none(207)
                    } else if fails {
                        none(403)
                    } else {
                        none(if *joining && *asked < 2 { 207 } else { 404 })
                    }
                }
                "PROPFIND" if r.target.ends_with("/big") => match *asked {
                    0 => none(404),
                    _ => item(&r.target, Some(data.len())),
                },
                "PROPFIND" => item(&r.target, None),
                "MKCOL" => none(201),
                "PUT" => {
                    data.extend_from_slice(&r.body);
                    none(201)
                }
                "MOVE" => {
                    *joining = true;
                    wishes += 1;
                    none(if wishes == 2 { 201 } else { 504 })
                }
                _ => none(204),
            }
        });
        let v = open(Protocol::WebDavHttp, port, FILES.trim_start_matches('/'));
        let r = store(&v, "big", b"content");
        // Another error would send all of it again.
        assert_eq!(r.map_err(|e| e.kind), if fails { Err(K::Io) } else { Ok(()) });
        assert_eq!(log.lock().unwrap().iter().filter(|m| *m == "MOVE").count(), 1 + case / 2);
    }
}

/// A wish to copy that got lost at once is told again, instead of waiting for a
/// file that nobody makes.
#[test]
fn a_lost_wish_to_copy_is_told_again() {
    let mut wishes = 0;
    let port = serve(move |r| {
        let none = |status| Some((status, String::new(), Vec::new()));
        match r.method.as_str() {
            "PROPFIND" if r.target.ends_with("/to") && wishes < 2 => none(404),
            "PROPFIND" if r.target.ends_with("/") => item(&r.target, None),
            "PROPFIND" => item(&r.target, Some(7)),
            "COPY" => {
                wishes += 1;
                none(if wishes == 1 { 502 } else { 201 })
            }
            _ => none(204),
        }
    });
    let v = open(Protocol::WebDavHttp, port, "dav");
    let start = Instant::now();
    v.copy_file(&VfsPath::posix("/from"), &VfsPath::posix("/to"), false).unwrap();
    assert!(start.elapsed() < Duration::from_secs(40), "{:?}", start.elapsed());
}

/// Nobody waits for a slow server after the job was cancelled.
#[test]
fn sending_can_be_cancelled() {
    for (location, size) in [("remote.php/dav/files/joe", 17 << 20), ("dav", 3 << 20), ("dav", 9)] {
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        let port = serve(move |r| {
            l.lock().unwrap().push(r.method.clone());
            let none = |status| Some((status, String::new(), Vec::new()));
            match r.method.as_str() {
                "PROPFIND" if r.target.ends_with("/f") => none(404),
                "PROPFIND" => item(&r.target, None),
                "PUT" => {
                    std::thread::sleep(Duration::from_secs(4));
                    none(201)
                }
                _ => none(201),
            }
        });
        let v = open(Protocol::WebDavHttp, port, location);
        let o = CreateOptions { size_hint: Some(size), ..Default::default() };
        let mut w = v.create(&VfsPath::posix("/f"), o).unwrap();
        let start = Instant::now();
        let check = |_| match start.elapsed() > Duration::from_secs(1) {
            true => Err(VfsError::cancelled()),
            false => Ok(()),
        };
        let data = vec![7; size as usize];
        let r = w.write_while(&data, &check).and_then(|()| w.finish_while(&check));
        assert_eq!(r.unwrap_err().kind, K::Cancelled, "{location} {size}");
        assert!(start.elapsed() < Duration::from_secs(3), "{location} {size}");
        // What the server has made of it after all does not stay there.
        while !log.lock().unwrap().contains(&"DELETE".to_string()) {
            assert!(start.elapsed() < Duration::from_secs(20), "{location} {size}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A server that keeps objects, loses the first answer about each new one, and
/// does not like it when they are there already.
#[test]
fn a_lost_answer_of_s3_makes_no_stranger_of_the_file() {
    let mut objects = BTreeMap::<String, Vec<u8>>::new();
    let port = serve(move |r| {
        let none = |status| Some((status, String::new(), Vec::new()));
        let path = r.target.split('?').next().unwrap().to_string();
        match r.method.as_str() {
            "GET" => Some((200, String::new(), b"<ListBucketResult/>".to_vec())),
            "HEAD" => match objects.get(&path) {
                Some(d) => {
                    let tag: String = Md5::digest(d).iter().map(|b| format!("{b:02x}")).collect();
                    let h = format!("content-length: {}\r\netag: \"{tag}\"\r\n", d.len());
                    Some((200, h, Vec::new()))
                }
                None => none(404),
            },
            "PUT" if objects.contains_key(&path) && r.headers.contains_key("if-none-match") => {
                none(412)
            }
            "PUT" => {
                let stranger = path.ends_with("other");
                objects.insert(path, if stranger { b"x".to_vec() } else { r.body.clone() });
                None
            }
            m => panic!("{m}"),
        }
    });
    let v = open(Protocol::S3Http, port, "bucket");
    store(&v, "mine", b"content").unwrap();
    // Somebody else was faster.
    assert_eq!(store(&v, "other", b"content").unwrap_err().kind, K::AlreadyExists);
}
