use std::net::Ipv6Addr;

use zeroize::Zeroizing;

use super::{CollectionError, admit_bytes, check_budget};
use crate::go_json::hex_digit;
use crate::wire::product::evidence::Evidence;

pub(in crate::monitor) fn collect_url(
    evidence: &mut Evidence,
    value: &str,
    received: bool,
    include_query: impl Fn(&str) -> bool,
) -> Result<(), CollectionError> {
    check_budget()?;
    if !value.bytes().any(|byte| matches!(byte, b'@' | b'?')) {
        return Ok(());
    }
    let Some((userinfo, query)) = components(value) else {
        return Ok(());
    };
    if let Some(userinfo) = userinfo {
        let (username, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        for value in [username, password] {
            let bytes = unescape(value, false).ok_or(())?;
            admit_bytes(evidence, &bytes, received)?;
        }
    }
    if query.matches('&').count() >= 10_000 {
        return Ok(());
    }
    for pair in query
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.contains(';'))
    {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if let (Some(key), Some(value)) = (unescape(key, true), unescape(value, true))
            && include_query(&String::from_utf8_lossy(&key))
        {
            admit_bytes(evidence, &value, received)?;
        }
    }
    Ok(())
}

fn components(value: &str) -> Option<(Option<&str>, &str)> {
    let (head, fragment) = value.split_once('#').unwrap_or((value, ""));
    if head.bytes().any(|byte| byte.is_ascii_control()) || !valid_percent(fragment) {
        return None;
    }
    let (path, query) = head.split_once('?').unwrap_or((head, ""));
    let (scheme, rest) = match path
        .split_once(':')
        .filter(|(scheme, _)| valid_scheme(scheme))
    {
        Some((scheme, rest)) if rest.starts_with('/') => (Some(scheme), rest),
        Some(_) => return Some((None, query)),
        None if path.split('/').next()?.contains(':') => return None,
        None => (None, path),
    };
    let Some(authority) = rest
        .strip_prefix("//")
        .filter(|_| scheme.is_some() || !rest.starts_with("///"))
    else {
        return valid_percent(rest).then_some((None, query));
    };
    let (authority, path) = authority.split_once('/').unwrap_or((authority, ""));
    let (userinfo, host) = authority
        .rsplit_once('@')
        .map_or((None, authority), |(info, host)| (Some(info), host));
    (valid_percent(path) && valid_host(host, scheme) && userinfo.is_none_or(valid_userinfo))
        .then_some((userinfo, query))
}

fn valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

fn valid_userinfo(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-._:~!$&'()*+,;=%@".contains(&byte))
        && valid_percent(value)
}

#[expect(
    clippy::disallowed_methods,
    reason = "RFC 3986 section 3.1 defines ASCII URL schemes"
)]
fn valid_host(host: &str, scheme: Option<&str>) -> bool {
    match host.rfind('[') {
        Some(0) => {
            let Some((address, port)) = host.get(1..).and_then(|host| host.rsplit_once(']')) else {
                return false;
            };
            let (ip, zone) = address
                .split_once("%25")
                .map_or((address, None), |(ip, zone)| (ip, Some(zone)));
            valid_port(port)
                && ip.parse::<Ipv6Addr>().is_ok()
                && zone.is_none_or(|zone| !zone.is_empty() && valid_host_bytes(zone, true))
        }
        Some(_) => false,
        None => {
            let strict_colons = scheme.is_some_and(|scheme| {
                scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
            });
            let port = if strict_colons {
                host.find(':')
            } else {
                host.rfind(':')
            };
            port.is_none_or(|start| valid_port(&host[start..])) && valid_host_bytes(host, false)
        }
    }
}

fn valid_port(port: &str) -> bool {
    port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
}

fn valid_host_bytes(value: &str, zone: bool) -> bool {
    let valid_ascii =
        |byte: u8| byte.is_ascii_alphanumeric() || b"-_.~!$&'()*+,;=:[]<>\"".contains(&byte);
    octets(value, false, |byte, escaped| {
        if !escaped {
            !byte.is_ascii() || valid_ascii(byte)
        } else if zone {
            matches!(byte, b'%' | b' ') || valid_ascii(byte)
        } else {
            byte == b'%' || !byte.is_ascii()
        }
    })
}

fn valid_percent(value: &str) -> bool {
    octets(value, false, |_, _| true)
}

fn unescape(value: &str, query: bool) -> Option<Zeroizing<Vec<u8>>> {
    let mut decoded = Zeroizing::new(Vec::with_capacity(value.len()));
    octets(value, query, |byte, _| {
        decoded.push(byte);
        true
    })
    .then_some(decoded)
}

fn octets(value: &str, query: bool, mut accept: impl FnMut(u8, bool) -> bool) -> bool {
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        let accepted = match byte {
            b'%' => {
                let Some((high, low)) = bytes
                    .next()
                    .and_then(hex_digit)
                    .zip(bytes.next().and_then(hex_digit))
                else {
                    return false;
                };
                accept((high << 4) | low, true)
            }
            b'+' if query => accept(b' ', false),
            _ => accept(byte, false),
        };
        if !accepted {
            return false;
        }
    }
    true
}
