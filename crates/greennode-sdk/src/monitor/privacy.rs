use std::{collections::BTreeMap, sync::LazyLock};

use serde_json::value::RawValue;
use zeroize::Zeroizing;

use crate::error::SafeText;
use crate::wire::product::evidence::Evidence;
use crate::{ApiError, Error, ErrorClass, Secret};

mod url;
pub(super) use url::collect_url;

#[derive(Clone, Copy)]
pub(super) enum CollectionError {
    Withheld,
    NonUtf8,
}

impl CollectionError {
    fn invalidate_received_evidence(self) -> Self {
        if !crate::wire::product::exit::incomplete_evidence() {
            crate::wire::product::exit::invalidate_received();
        }
        self
    }

    pub(super) fn into_error(self, operation: &'static str, evidence: &Evidence) -> Error {
        match self {
            Self::Withheld => privacy_limit(operation, evidence),
            Self::NonUtf8 => Error::new(ErrorClass::InvalidInput),
        }
    }
}

impl From<()> for CollectionError {
    fn from((): ()) -> Self {
        Self::Withheld
    }
}

pub(super) fn collect_received<T>(
    collect: impl FnOnce() -> Result<T, CollectionError>,
) -> Result<T, CollectionError> {
    collect().map_err(CollectionError::invalidate_received_evidence)
}

pub(super) enum JsonValue<'a> {
    Text(&'a str),
    Number(&'a str),
}

pub(super) fn collect_json(
    input: &str,
    sensitive_key: impl Fn(&str) -> bool,
    mut collect: impl FnMut(JsonValue<'_>, bool) -> Result<(), CollectionError>,
) -> Result<(), CollectionError> {
    let Some(Ok(raw)) = crate::go_json::stream_values(input.as_bytes()).next() else {
        return Ok(());
    };
    let text = crate::model::wire::go_json(raw);
    visit_json(&text, false, 128, &sensitive_key, &mut collect)
}

fn visit_json(
    raw: &str,
    sensitive: bool,
    depth: usize,
    sensitive_key: &impl Fn(&str) -> bool,
    collect: &mut impl FnMut(JsonValue<'_>, bool) -> Result<(), CollectionError>,
) -> Result<(), CollectionError> {
    let depth = depth.checked_sub(1).ok_or(())?;
    match raw.as_bytes().first() {
        Some(b'[') => {
            for item in serde_json::from_str::<Vec<&RawValue>>(raw).map_err(|_| ())? {
                visit_json(item.get(), sensitive, depth, sensitive_key, collect)?;
            }
        }
        Some(b'{') => {
            for (key, item) in
                serde_json::from_str::<BTreeMap<String, &RawValue>>(raw).map_err(|_| ())?
            {
                visit_json(
                    item.get(),
                    sensitive || sensitive_key(&key),
                    depth,
                    sensitive_key,
                    collect,
                )?;
            }
        }
        Some(b'"') => {
            let text: String = serde_json::from_str(raw).map_err(|_| ())?;
            collect(JsonValue::Text(&text), sensitive)?;
        }
        Some(b'-' | b'0'..=b'9') => collect(JsonValue::Number(raw), sensitive)?,
        _ => (),
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum Authorization<'a> {
    Basic(&'a str),
    Bearer(&'a str),
}

impl<'a> Authorization<'a> {
    pub(super) fn of(value: &'a str) -> Option<Self> {
        let value = value.trim();
        let (scheme, token) = value.split_once(' ').unwrap_or((value, ""));
        let folded = || scheme.chars().map(crate::go_text::go_simple_fold);
        if folded().eq("BASIC".chars()) {
            Some(Self::Basic(token.trim()))
        } else if folded().eq("BEARER".chars()) {
            Some(Self::Bearer(token.trim()))
        } else {
            None
        }
    }

    pub(super) fn token(self) -> &'a str {
        match self {
            Self::Basic(token) | Self::Bearer(token) => token,
        }
    }

    pub(super) fn collect(
        self,
        evidence: &mut Evidence,
        received: bool,
    ) -> Result<(), CollectionError> {
        match self {
            Self::Basic(token) => collect_basic(evidence, token, received),
            Self::Bearer(token) => admit_bytes(evidence, token.as_bytes(), received),
        }
    }
}

fn collect_basic(
    evidence: &mut Evidence,
    encoded: &str,
    received: bool,
) -> Result<(), CollectionError> {
    static GO_BASE64: LazyLock<Result<data_encoding::Encoding, data_encoding::SpecificationError>> =
        LazyLock::new(|| {
            let mut specification = data_encoding::BASE64.specification();
            specification.ignore.push_str("\r\n");
            specification.check_trailing_bits = false;
            specification.encoding()
        });
    let Some(length) = basic_length(encoded) else {
        return Ok(());
    };
    let decoder = GO_BASE64.as_ref().map_err(|_| ())?;
    let capacity = decoder.decode_len(encoded.len()).map_err(|_| ())?;
    let mut decoded = Zeroizing::new(vec![0; capacity]);
    let actual = decoder
        .decode_mut(encoded.as_bytes(), &mut decoded)
        .map_err(|_| ())?;
    if actual != length {
        return Err(CollectionError::Withheld);
    }
    let decoded = decoded.get(..actual).ok_or(())?;
    for value in std::iter::once(decoded).chain(decoded.splitn(2, |&byte| byte == b':')) {
        admit_bytes(evidence, value, received)?;
    }
    Ok(())
}

fn basic_length(encoded: &str) -> Option<usize> {
    let mut symbols = 0;
    let mut padding = 0;
    for byte in encoded.bytes() {
        match byte {
            b'\r' | b'\n' => (),
            b'=' if padding < 2 => padding += 1,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' if padding == 0 => symbols += 1,
            _ => return None,
        }
    }
    let total: usize = symbols + padding;
    total.is_multiple_of(4).then(|| total / 4 * 3 - padding)
}

fn admit_bytes(
    evidence: &mut Evidence,
    bytes: &[u8],
    received: bool,
) -> Result<(), CollectionError> {
    let value = std::str::from_utf8(bytes).map_err(|_| {
        if received {
            CollectionError::NonUtf8.invalidate_received_evidence()
        } else {
            CollectionError::NonUtf8
        }
    })?;
    evidence.add_diagnostic_redaction(&Secret::new(value), received);
    check_budget()
}

pub(super) fn check_budget() -> Result<(), CollectionError> {
    if crate::wire::product::exit::admission_exhausted() {
        return Err(CollectionError::Withheld);
    }
    Ok(())
}

pub(super) fn privacy_limit(operation: &'static str, evidence: &Evidence) -> crate::Error {
    Error::from_api(ApiError::new(
        operation,
        None,
        SafeText::new("InvalidResponse", &[]),
        SafeText::new("credential observation failed; response withheld", &[]),
        false,
    ))
    .screen_api(&|text| evidence.text_reflects(text))
}
