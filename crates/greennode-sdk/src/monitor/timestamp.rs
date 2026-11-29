use regex_lite::Regex;
use std::sync::LazyLock;
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

pub(super) enum Layout {
    Rfc3339,
    ResponseTime,
}

static RESPONSE_TIME: LazyLock<Result<Regex, regex_lite::Error>> = LazyLock::new(|| {
    Regex::new(
        r"\A[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt][0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?([Zz]|[+-]([01][0-9]|2[0-3]):[0-5][0-9])\z",
    )
});

#[expect(
    clippy::disallowed_methods,
    reason = "Go time.Parse accepts ASCII RFC3339 timestamps"
)]
pub(super) fn parse_timestamp(text: &str, layout: Layout) -> Option<OffsetDateTime> {
    let normalized = match layout {
        Layout::Rfc3339 => normalize_rfc3339(text)?,
        Layout::ResponseTime => {
            if !RESPONSE_TIME.as_ref().ok()?.is_match(text) {
                return None;
            }
            text.to_ascii_uppercase()
        }
    };
    if normalized.as_bytes().get(17..19) == Some(b"60") {
        return None;
    }
    OffsetDateTime::parse(&normalized, &Rfc3339)
        .ok()
        .or_else(|| with_offset_carry(&normalized))
}

fn normalize_rfc3339(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.get(10) != Some(&b'T') || text.ends_with('z') {
        return None;
    }
    let mut normalized = text.replace(',', ".");
    if bytes.get(11).is_some_and(u8::is_ascii_digit) && bytes.get(12) == Some(&b':') {
        normalized.insert(11, '0');
    }
    Some(normalized)
}

fn with_offset_carry(text: &str) -> Option<OffsetDateTime> {
    let start = text.len().checked_sub(6)?;
    let [sign, h1, h2, b':', m1, m2] = text.as_bytes().get(start..)? else {
        return None;
    };
    let sign = match sign {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let pair = |first: &u8, second: &u8| {
        (first.is_ascii_digit() && second.is_ascii_digit())
            .then(|| i32::from(first - b'0') * 10 + i32::from(second - b'0'))
    };
    let hour = pair(h1, h2)?;
    let minute = pair(m1, m2)?;
    if hour > 24 || minute > 60 {
        return None;
    }
    let offset = UtcOffset::from_whole_seconds(sign * (hour * 3600 + minute * 60)).ok()?;
    let local = OffsetDateTime::parse(&format!("{}Z", text.get(..start)?), &Rfc3339).ok()?;
    Some(local.replace_offset(offset))
}
