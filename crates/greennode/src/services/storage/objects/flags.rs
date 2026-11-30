use std::{ffi::OsStr, time::Duration};

use clap::{ArgMatches, parser::ValueSource};

use crate::cli::{
    Invocation,
    dispatch::{Format, LocalError},
};

use super::Action;

pub(super) struct Values<'a> {
    pub(super) region: &'a str,
    pub(super) credentials: &'a str,
    pub(super) bucket: &'a str,
    pub(super) key: &'a str,
    pub(super) source_bucket: &'a str,
    pub(super) source_key: &'a str,
    pub(super) prefix: &'a str,
    pub(super) delimiter: &'a str,
    pub(super) token: &'a str,
    pub(super) max_keys: i32,
    pub(super) timeout: Duration,
    pub(super) replace: bool,
    pub(super) path: &'a str,
    pub(super) max_download: i64,
}

impl<'a> Values<'a> {
    pub(super) fn parse(action: Action, args: &'a ArgMatches) -> Result<Self, LocalError> {
        let yes = boolean(args, "yes");
        let replace = boolean(args, "replace");
        if action == Action::Copy && !(replace && yes) {
            return Err(LocalError::usage(
                "native create-only copy is unavailable; copy-object requires --replace --yes",
            ));
        }
        if action == Action::Delete && !yes {
            return Err(LocalError::usage("delete-object requires --yes"));
        }
        for name in ["region", "project-id"] {
            if args.value_source(name) == Some(ValueSource::CommandLine) {
                let resource = if action.transfer() {
                    "--s3-region, --bucket, and --key"
                } else {
                    "--s3-region and --bucket"
                };
                return Err(LocalError::usage(format!(
                    "--{name} does not select an S3 resource; use {resource}"
                )));
            }
        }
        let region = text(args, "s3-region");
        if !matches!(region, "HCM04" | "HAN02") {
            return Err(LocalError::usage("--s3-region must be HCM04 or HAN02"));
        }
        let credentials = text(args, "s3-credentials-file");
        if !valid_file(credentials) {
            return Err(LocalError::usage(
                "--s3-credentials-file must name a private file",
            ));
        }
        let bucket = text(args, "bucket");
        if !valid_bucket(bucket) {
            return Err(LocalError::usage(
                "--bucket must be a valid storage bucket name",
            ));
        }
        let timeout = match args
            .try_get_one::<String>("transfer-timeout")
            .ok()
            .flatten()
        {
            Some(value) => parse_duration(value),
            None => Some(Duration::from_secs(300)),
        }
        .filter(|value| (Duration::from_secs(1)..=Duration::from_secs(3600)).contains(value));
        let checked_timeout =
            || timeout.ok_or_else(|| LocalError::usage("--transfer-timeout must be 1s through 1h"));
        if matches!(action, Action::List | Action::Head) {
            checked_timeout()?;
        }
        let key = text(args, "key");
        if action != Action::List && !valid_key(key) {
            return Err(LocalError::usage(
                "--key must contain 1 through 1024 UTF-8 bytes",
            ));
        }
        let source_bucket = text(args, "source-bucket");
        let source_key = text(args, "source-key");
        if action == Action::Copy {
            if !valid_bucket(source_bucket) {
                return Err(LocalError::usage(
                    "--source-bucket must be a valid storage bucket name",
                ));
            }
            if !valid_key(source_key) {
                return Err(LocalError::usage(
                    "--source-key must contain 1 through 1024 UTF-8 bytes",
                ));
            }
            if source_bucket == bucket && source_key == key {
                return Err(LocalError::usage("source and destination must be distinct"));
            }
        }
        let timeout = checked_timeout()?;
        let max_keys = number(args, "max-keys", 1000);
        let prefix = text(args, "prefix");
        let delimiter = text(args, "delimiter");
        let token = text(args, "continuation-token");
        if !(1..=1000).contains(&max_keys) {
            return Err(LocalError::usage("--max-keys must be 1 through 1000"));
        }
        if prefix.len() > 1024 {
            return Err(LocalError::usage(
                "--prefix must contain at most 1024 UTF-8 bytes",
            ));
        }
        if !matches!(delimiter, "" | "/") {
            return Err(LocalError::usage("--delimiter must be empty or /"));
        }
        if token.len() > 8192 || token.bytes().any(|byte| byte.is_ascii_control()) {
            return Err(LocalError::usage(
                "--continuation-token must be UTF-8, at most 8 KiB, without control bytes",
            ));
        }
        let max_download = number(
            args,
            "max-download-bytes",
            greennode_sdk::storage::DEFAULT_MAX_DOWNLOAD_BYTES,
        );
        if !(1..i64::MAX).contains(&max_download) {
            return Err(LocalError::usage(
                "--max-download-bytes must be positive and at most 9223372036854775806",
            ));
        }
        let path = if action.transfer() {
            let name = if action == Action::Put {
                "body"
            } else {
                "destination"
            };
            let path = text(args, name);
            if !valid_file(path) {
                return Err(LocalError::usage(format!(
                    "--{name} must name a regular file"
                )));
            }
            if replace && !yes {
                return Err(LocalError::usage("--replace requires --yes"));
            }
            if action == Action::Put && region == "HAN02" && !replace {
                return Err(LocalError::usage(
                    "HAN02 create-only PUT is unavailable; explicit replacement requires --replace --yes",
                ));
            }
            path
        } else {
            ""
        };
        Ok(Self {
            region,
            credentials,
            bucket,
            key,
            source_bucket,
            source_key,
            prefix,
            delimiter,
            token,
            max_keys: max_keys as i32,
            timeout,
            replace,
            path,
            max_download,
        })
    }
}

pub(super) fn text<'a>(args: &'a ArgMatches, name: &str) -> &'a str {
    args.try_get_one::<String>(name)
        .ok()
        .flatten()
        .map_or("", String::as_str)
}

fn boolean(args: &ArgMatches, name: &str) -> bool {
    args.try_get_one::<bool>(name)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false)
}

fn number(args: &ArgMatches, name: &str, default: i64) -> i64 {
    args.try_get_one::<i64>(name)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(default)
}

fn valid_file(value: &str) -> bool {
    !matches!(value, "" | "-") && !value.starts_with("file://")
}
fn valid_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1024
}
fn valid_bucket(value: &str) -> bool {
    value.len() <= 255
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(super) fn output(value: &str) -> Result<Option<Format>, LocalError> {
    if value.is_empty() {
        return Ok(None);
    }
    Format::parse(value)
        .map(Some)
        .ok_or_else(|| LocalError::usage("--output must be json, table, or text"))
}

pub(super) fn config_error(message: impl std::fmt::Display) -> LocalError {
    LocalError {
        code: "InvalidConfig",
        message: format!("vngcloud: invalid config: {message}").into(),
        exit: 2,
    }
}

pub(super) fn read_only(source: impl std::fmt::Display) -> LocalError {
    LocalError {
        code: "ReadOnly",
        message: format!("read-only: refused by {source}").into(),
        exit: 2,
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "Go read-only setting tokens are ASCII"
)]
pub(super) fn latch(value: &str, source: &str) -> Result<bool, LocalError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
        return Ok(false);
    }
    if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
        return Ok(true);
    }
    Err(config_error(format!(
        "{source} must be 1, true, 0, false, or empty"
    )))
}

pub(super) fn pre_config(
    args: &ArgMatches,
    invocation: &Invocation<'_>,
    action: Action,
) -> Result<(), LocalError> {
    if boolean(args, "read-only") {
        return if action.write() {
            Err(read_only("--read-only"))
        } else {
            Ok(())
        };
    }
    for source in ["GREENNODE_READ_ONLY", "VNGCLOUD_READ_ONLY"] {
        let value = invocation.source.var_os(OsStr::new(source));
        let value = value
            .as_deref()
            .map(OsStr::to_string_lossy)
            .unwrap_or_default();
        if latch(&value, source)? && action.write() {
            return Err(read_only(source));
        }
    }
    Ok(())
}

fn parse_duration(value: &str) -> Option<Duration> {
    let mut rest = value.strip_prefix('+').unwrap_or(value);
    let mut nanos = 0u64;
    while !rest.is_empty() {
        let digits = rest.trim_start_matches(|ch: char| ch.is_ascii_digit());
        let integer = &rest[..rest.len() - digits.len()];
        rest = digits;
        let mut fraction = "";
        if let Some(digits) = rest.strip_prefix('.') {
            rest = digits.trim_start_matches(|ch: char| ch.is_ascii_digit());
            fraction = &digits[..digits.len() - rest.len()];
        }
        if integer.is_empty() && fraction.is_empty() {
            return None;
        }
        let (unit, scale) = [
            ("ns", 1),
            ("us", 1_000),
            ("µs", 1_000),
            ("μs", 1_000),
            ("ms", 1_000_000),
            ("s", 1_000_000_000),
            ("m", 60_000_000_000),
            ("h", 3_600_000_000_000),
        ]
        .into_iter()
        .find(|(unit, _)| rest.starts_with(unit))?;
        rest = rest.strip_prefix(unit)?;
        let integer = if integer.is_empty() {
            0
        } else {
            integer.parse::<u64>().ok()?
        };
        let fraction = &fraction[..fraction.len().min(19)];
        let fractional = if fraction.is_empty() {
            0
        } else {
            (fraction.parse::<u128>().ok()? * u128::from(scale) / 10u128.pow(fraction.len() as u32))
                as u64
        };
        nanos = nanos.checked_add(integer.checked_mul(scale)?.checked_add(fractional)?)?;
    }
    Some(Duration::from_nanos(nanos))
}

pub(super) fn escape_json(value: &str) -> String {
    use std::fmt::Write;
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '<' | '>' | '&' | '\u{7f}'..='\u{9f}' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            let _ = write!(escaped, "\\u{:04x}", u32::from(ch));
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

pub(super) fn redact(
    value: &str,
    credentials: &greennode_sdk::storage::ObjectCredentials,
) -> String {
    const MASK: &str = "[redacted]";
    let (normalized, _) = greennode_sdk::go_case::credential_key_forms(value.as_bytes());
    if normalized.contains("clientsecret") {
        return MASK.to_owned();
    }
    let mut matches = Vec::new();
    for credential in [&credentials.access_key_id, &credentials.secret_access_key] {
        let secret = credential.expose_secret();
        let quoted = zeroize::Zeroizing::new(escape_json(
            &serde_json::to_string(secret).unwrap_or_default(),
        ));
        let escaped = quoted
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(secret);
        for form in [
            secret,
            escaped,
            secret
                .trim()
                .get(..)
                .filter(|value| value.len() >= 8)
                .unwrap_or_default(),
        ]
        .into_iter()
        .filter(|value| !value.is_empty())
        {
            for (offset, matched) in value.match_indices(form) {
                if secret.len() < 8 {
                    return MASK.to_owned();
                }
                matches.push((offset, offset + matched.len()));
            }
        }
    }
    matches.sort_unstable();
    let mut result = String::new();
    let mut end = 0;
    for (start, next) in matches {
        if start >= end {
            result.push_str(&value[end..start]);
            result.push_str(MASK);
        }
        end = end.max(next);
    }
    result.push_str(&value[end..]);
    result
}
