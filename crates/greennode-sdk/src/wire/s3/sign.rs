use std::collections::BTreeMap;
use std::fmt::Write;

use data_encoding::HEXLOWER;
use hmac::{Hmac, KeyInit, Mac};
use http::{HeaderMap, HeaderValue, Method, Uri, header};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, UtcOffset};
use zeroize::Zeroizing;

use crate::Secret;

fn encode(value: &str, path: bool) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) || (path && byte == b'/') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

pub(crate) fn path_and_query(path: &str, query: &[(&str, &str)]) -> String {
    let mut target = encode(path, true);
    let mut pairs: Vec<_> = query
        .iter()
        .map(|(key, value)| (encode(key, false), encode(value, false)))
        .collect();
    pairs.sort_unstable();
    for ((key, value), delimiter) in pairs
        .into_iter()
        .zip(std::iter::once('?').chain(std::iter::repeat('&')))
    {
        let _ = write!(target, "{delimiter}{key}={value}");
    }
    target
}

pub(super) struct Signing<'a> {
    pub(super) region: &'a str,
    pub(super) access_key: &'a Secret,
    pub(super) secret_key: &'a Secret,
    pub(super) now: OffsetDateTime,
}

impl Signing<'_> {
    pub(super) fn apply(
        &self,
        method: &Method,
        uri: &Uri,
        headers: &mut HeaderMap,
        hash: &[u8; 32],
    ) -> Result<Secret, ()> {
        let now = self.now.to_offset(UtcOffset::UTC);
        if !(0..=9999).contains(&now.year()) {
            return Err(());
        }
        let date = format!(
            "{:04}{:02}{:02}",
            now.year(),
            u8::from(now.month()),
            now.day()
        );
        let stamp = format!(
            "{date}T{:02}{:02}{:02}Z",
            now.hour(),
            now.minute(),
            now.second()
        );
        let hash = HEXLOWER.encode(hash);
        headers.insert("x-amz-date", HeaderValue::from_str(&stamp).map_err(|_| ())?);
        headers.insert(
            "x-amz-content-sha256",
            HeaderValue::from_str(&hash).map_err(|_| ())?,
        );
        headers.remove(header::AUTHORIZATION);
        let host = uri.authority().ok_or(())?.as_str();
        let mut values = BTreeMap::from([("host", vec![host.to_owned()])]);
        for (name, value) in headers.iter().filter(|(name, _)| **name != header::HOST) {
            let value = std::str::from_utf8(value.as_bytes()).map_err(|_| ())?;
            let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
            values.entry(name.as_str()).or_default().push(value);
        }
        let signed = values.keys().copied().collect::<Vec<_>>().join(";");
        let mut canonical_headers = String::new();
        for (name, values) in values {
            let _ = writeln!(canonical_headers, "{name}:{}", values.join(","));
        }
        let canonical = Zeroizing::new(format!(
            "{method}\n{}\n{}\n{canonical_headers}\n{signed}\n{hash}",
            uri.path(),
            uri.query().unwrap_or_default()
        ));
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let digest = Sha256::digest(canonical.as_bytes());
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            HEXLOWER.encode(&digest)
        );
        let key = Zeroizing::new(format!("AWS4{}", self.secret_key.expose_secret()));
        let mut derived = hmac(key.as_bytes(), &date)?;
        for part in [self.region, "s3", "aws4_request"] {
            derived = hmac(derived.as_ref(), part)?;
        }
        let signature = Secret::new(HEXLOWER.encode(hmac(derived.as_ref(), &to_sign)?.as_ref()));
        let value = Zeroizing::new(format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}",
            self.access_key.expose_secret(),
            signature.expose_secret()
        ));
        let mut authorization = HeaderValue::from_bytes(value.as_bytes()).map_err(|_| ())?;
        authorization.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, authorization);
        Ok(signature)
    }
}

fn hmac(key: &[u8], value: &str) -> Result<Zeroizing<[u8; 32]>, ()> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| ())?;
    mac.update(value.as_bytes());
    Ok(Zeroizing::new(mac.finalize().into_bytes().into()))
}
