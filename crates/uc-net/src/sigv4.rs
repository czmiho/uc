//! AWS Signature Version 4, which S3 and everything compatible with it use.

use crate::http::encode;
use jiff::Timestamp;
use ring::{digest, hmac};

pub struct Key<'a> {
    pub id: &'a str,
    pub secret: &'a str,
    pub region: &'a str,
    pub service: &'a str,
}

pub fn hex(b: impl AsRef<[u8]>) -> String {
    b.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256(b: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, b))
}

/// For the address and for signing, which wants the parameters in order.
pub fn query(q: &[(&str, &str)]) -> String {
    let mut q: Vec<_> =
        q.iter().map(|(k, v)| (encode(k.as_bytes(), false), encode(v.as_bytes(), false))).collect();
    q.sort();
    q.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
}

/// The `Authorization` header. `path` and `query` are encoded, names of
/// `headers` in lower case. All of them are signed.
pub fn authorization(
    key: &Key<'_>,
    at: Timestamp,
    method: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    payload: &str,
) -> String {
    let mut headers = headers.to_vec();
    headers.sort();
    let names = headers.iter().map(|h| h.0).collect::<Vec<_>>().join(";");
    let list: String = headers
        .iter()
        .map(|(k, v)| format!("{k}:{}\n", v.split_whitespace().collect::<Vec<_>>().join(" ")))
        .collect();
    let request = format!("{method}\n{path}\n{query}\n{list}\n{names}\n{payload}");
    let (day, time) = (at.strftime("%Y%m%d").to_string(), at.strftime("%Y%m%dT%H%M%SZ"));
    let scope = format!("{day}/{}/{}/aws4_request", key.region, key.service);
    let text = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{}", sha256(request.as_bytes()));
    let mac = |k: &[u8], v: &str| {
        hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, k), v.as_bytes()).as_ref().to_vec()
    };
    let mut k = format!("AWS4{}", key.secret).into_bytes();
    for part in [&day, key.region, key.service, "aws4_request", &text] {
        k = mac(&k, part);
    }
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={}",
        key.id,
        hex(k)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples that Amazon publishes in its documentation of S3 and in
    /// the test suite of the signature.
    #[test]
    fn published_examples() {
        let at = "2013-05-24T00:00:00Z".parse().unwrap();
        let key = Key {
            id: "AKIAIOSFODNN7EXAMPLE",
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            region: "us-east-1",
            service: "s3",
        };
        let empty = sha256(b"");
        let base = [("host", "examplebucket.s3.amazonaws.com"), ("x-amz-date", "20130524T000000Z")];
        let sign = |method, path, query: &str, more: &[(&str, &str)], payload: &str| {
            let h = [&base[..], more, &[("x-amz-content-sha256", payload)]].concat();
            let a = authorization(&key, at, method, path, query, &h, payload);
            a.rsplit_once("Signature=").unwrap().1.to_string()
        };
        assert_eq!(
            sign("GET", "/test.txt", "", &[("range", "bytes=0-9")], &empty),
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        let put = [
            ("date", "Fri, 24 May 2013 00:00:00 GMT"),
            ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
        ];
        assert_eq!(
            sign("PUT", "/test%24file.text", "", &put, &sha256(b"Welcome to Amazon S3.")),
            "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        );
        assert_eq!(
            sign("GET", "/", "lifecycle=", &[], &empty),
            "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"
        );
        assert_eq!(
            sign("GET", "/", &query(&[("prefix", "J"), ("max-keys", "2")]), &[], &empty),
            "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
        );
        let at = "2015-08-30T12:36:00Z".parse().unwrap();
        let key =
            Key { id: "AKIDEXAMPLE", secret: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", ..key };
        let key = Key { service: "service", ..key };
        let h = [("host", "example.amazonaws.com"), ("x-amz-date", "20150830T123600Z")];
        let a = authorization(&key, at, "GET", "/", "", &h, &empty);
        assert_eq!(
            a,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
             SignedHeaders=host;x-amz-date, \
             Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }
}
