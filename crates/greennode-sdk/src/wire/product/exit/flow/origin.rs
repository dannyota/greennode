use super::{RawValue, Scalar, array, object, origin, scalar};
use zeroize::Zeroizing;

pub(super) fn sensitive_url(value: &str) -> bool {
    let value = value.trim();
    if value.starts_with("//") || value.starts_with('/') && value.contains(['?', '#']) {
        return true;
    }
    let Some((scheme, rest)) = value.split_once(':') else {
        return false;
    };
    if !scheme
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic)
        || !scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        return false;
    }
    rest.starts_with("//")
        || rest.contains(['@', '?', '#'])
        || [
            "http",
            "https",
            "ftp",
            "ftps",
            "ws",
            "wss",
            "data",
            "mailto",
            "ssh",
            "sftp",
            "smb",
            "ldap",
            "ldaps",
            "redis",
            "rediss",
            "postgres",
            "postgresql",
            "mysql",
            "mongodb",
            "amqp",
            "amqps",
            "jdbc",
        ]
        .iter()
        .any(|candidate| crate::go_text::go_equal_fold(scheme, candidate))
}

pub(crate) fn sensitive_field(name: &str) -> bool {
    let folded = Zeroizing::new(crate::go_text::go_lower(name));
    let name = Zeroizing::new(folded.replace(['-', '_'], ""));
    if matches!(
        name.as_str(),
        "passwordlength" | "accesstokenlifespan" | "allowedheaders" | "exposedheaders"
    ) {
        return false;
    }
    name.contains("url")
        || name.ends_with("uri")
        || name.ends_with("uris")
        || name.contains("webhook")
        || name.contains("authorization")
        || name.contains("cookie")
        || name.contains("password")
        || name.contains("credential")
        || name.contains("secret")
        || name.contains("token")
        || name.contains("privatekey")
        || name.contains("passphrase")
        || name.contains("userdata")
        || name.ends_with("headers")
        || name.ends_with("headervalue")
        || name.ends_with("body")
        || matches!(
            name.as_str(),
            "header"
                | "originhostheader"
                | "healthcheckpath"
                | "healthcheckdomainname"
                | "username"
                | "apikey"
                | "accesskey"
                | "accesskeyid"
                | "clientid"
                | "otp"
                | "otpref"
        )
}

pub(crate) fn input<T: serde::Serialize>(value: &T, default: Option<&T>) {
    let data = Zeroizing::new(serde_json::to_vec(value).expect("origin input must serialize"));
    let baseline = default.map(|value| {
        Zeroizing::new(serde_json::to_vec(value).expect("default origin input must serialize"))
    });
    let input: &RawValue = serde_json::from_slice(&data).expect("origin input must be JSON");
    let default = baseline.as_ref().map(|bytes| {
        serde_json::from_slice::<&RawValue>(bytes).expect("default input must be JSON")
    });
    collect(input, default, default.is_some(), 0);
}

fn collect(input: &RawValue, default: Option<&RawValue>, has_baseline: bool, depth: usize) {
    assert!(depth < 128, "flow check origin nesting limit exceeded");
    if default.is_some_and(|baseline| baseline.get() == input.get()) {
        return;
    }

    match input.get().as_bytes().first() {
        Some(b'{') => {
            let baseline = default
                .filter(|value| value.get().starts_with('{'))
                .map(object);
            for (key, value) in object(input) {
                if sensitive_field(&key.0) {
                    continue;
                }
                collect(
                    value,
                    baseline.as_ref().and_then(|map| map.get(&key).copied()),
                    has_baseline,
                    depth + 1,
                );
            }
        }
        Some(b'[') => {
            let baseline = default
                .filter(|value| value.get().starts_with('['))
                .map(array);
            for (index, value) in array(input).into_iter().enumerate() {
                collect(
                    value,
                    baseline
                        .as_ref()
                        .and_then(|values| values.get(index).copied()),
                    has_baseline,
                    depth + 1,
                );
            }
        }
        _ => scalar(input, |value| {
            let unset = !has_baseline
                && match value {
                    Scalar::Text(value) => value.is_empty(),
                    Scalar::Number(value) => {
                        value.split(['e', 'E']).next().is_some_and(|mantissa| {
                            mantissa
                                .bytes()
                                .all(|byte| matches!(byte, b'0' | b'.' | b'-'))
                        })
                    }
                    Scalar::Boolean(value) => value == "false",
                };
            if !unset {
                origin(value);
            }
            Ok::<(), std::convert::Infallible>(())
        })
        .expect("origin collection is infallible"),
    }
}
