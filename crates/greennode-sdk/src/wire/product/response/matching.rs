use std::{cell::OnceCell, ops::Range};
use zeroize::Zeroizing;

use super::{
    Screen, SentCredentials,
    budget::ScanBudget,
    index::{HistoryMatch, Selection, View},
    marker,
};
use crate::go_json::{
    escaped_code_unit, hex_digit, printable_byte_prefix, repeated_code_unit_prefix,
};
use crate::wire::product::evidence::SharedIndex;

#[cfg(test)]
pub(super) const BLOCK: usize = 24 << 10;

#[derive(Clone, Copy)]
pub(super) enum MatchContext {
    ErrorText,
    Metadata,
    Text,
    Identifier,
}

pub(super) fn matches_credential_forms(
    text: &[u8],
    credentials: &SentCredentials,
    context: MatchContext,
) -> bool {
    !BodyMatcher::new(credentials, text.len())
        .scan_context(text, context)
        .is_clean()
}

enum Work<'a> {
    Owned(ScanBudget),
    Shared(&'a ScanBudget),
}

pub(crate) struct PreparedSelection {
    shared: SharedIndex,
    selection: Selection,
}

pub(crate) struct BodyMatcher<'a> {
    credentials: Option<&'a SentCredentials>,
    work: Work<'a>,
    prepared: OnceCell<Option<std::sync::Arc<PreparedSelection>>>,
    meter_setup: bool,
}

pub(crate) struct ReceiptMatcher<'a>(BodyMatcher<'a>);

impl<'a> std::ops::Deref for ReceiptMatcher<'a> {
    type Target = BodyMatcher<'a>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> BodyMatcher<'a> {
    pub(crate) fn new(credentials: &'a SentCredentials, len: usize) -> Self {
        Self {
            credentials: Some(credentials),
            work: Work::Owned(super::active_budget().unwrap_or_else(|| ScanBudget::new(len))),
            prepared: OnceCell::new(),
            meter_setup: false,
        }
    }

    pub(crate) fn shared(credentials: &'a SentCredentials, budget: &'a ScanBudget) -> Self {
        Self {
            credentials: Some(credentials),
            work: Work::Shared(budget),
            prepared: OnceCell::new(),
            meter_setup: false,
        }
    }

    pub(in crate::wire::product) fn for_receipt(
        credentials: &'a SentCredentials,
        budget: &'a ScanBudget,
    ) -> ReceiptMatcher<'a> {
        ReceiptMatcher(Self {
            meter_setup: true,
            ..Self::shared(credentials, budget)
        })
    }

    pub(in crate::wire::product) fn admitted_reflects(
        shared: SharedIndex,
        input: &[u8],
        budget: &'a ScanBudget,
    ) -> bool {
        let selection = shared
            .read(|index| {
                let mut selector = super::index::Selector::default();
                for root in 0..index.admission_count() {
                    selector.insert(root);
                }
                budget.spend(|work| index.select(selector, work))
            })
            .flatten();
        selection.is_none_or(|selection| {
            let prepared = std::sync::Arc::new(PreparedSelection { shared, selection });
            Self::from_selection(prepared, budget).reflects(input, false)
        })
    }

    pub(in crate::wire::product) fn from_selection(
        selection: std::sync::Arc<PreparedSelection>,
        budget: &'a ScanBudget,
    ) -> Self {
        Self {
            credentials: None,
            work: Work::Shared(budget),
            prepared: OnceCell::from(Some(selection)),
            meter_setup: false,
        }
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn with_work(
        credentials: &'a SentCredentials,
        remaining: usize,
    ) -> Self {
        Self {
            credentials: Some(credentials),
            work: Work::Owned(ScanBudget::with_total(remaining)),
            prepared: OnceCell::new(),
            meter_setup: false,
        }
    }

    pub(crate) fn budget(&self) -> &ScanBudget {
        match &self.work {
            Work::Owned(work) => work,
            Work::Shared(work) => work,
        }
    }

    pub(in crate::wire::product) fn selection(&self) -> Option<&std::sync::Arc<PreparedSelection>> {
        if !self.budget().charge(0)
            || self.meter_setup
                && self
                    .credentials
                    .is_some_and(SentCredentials::has_incomplete_signin)
        {
            return None;
        }
        self.prepared
            .get_or_init(|| {
                let credentials = self.credentials?;
                let key = credentials.selection_key();
                if let Some(selection) = self.budget().cached_selection(&key) {
                    return Some(selection);
                }
                let budget = self.meter_setup.then(|| self.budget());
                credentials.prepare_matcher_with(budget)?;
                let (shared, selector) = credentials.matcher_selection_with(budget)?;
                let selection = shared
                    .read(|index| self.budget().spend(|work| index.select(selector, work)))??;
                let selection = std::sync::Arc::new(PreparedSelection { shared, selection });
                self.budget().remember_selection(key, selection.clone());
                Some(selection)
            })
            .as_ref()
    }

    fn with_view<T>(&self, f: impl FnOnce(&View<'_>) -> Option<T>) -> Option<T> {
        let prepared = self.selection()?;
        prepared
            .shared
            .read(|index| f(&index.view(&prepared.selection)))?
    }

    pub(crate) fn raw(&self, input: &[u8]) -> bool {
        self.with_view(|view| self.budget().spend(|work| view.raw(input, work)))
            .unwrap_or(true)
    }

    pub(crate) fn raw_or_percent_decoded(&self, bytes: &[u8]) -> bool {
        self.raw(bytes)
            || !self.budget().charge(bytes.len())
            || percent_decode(bytes).is_some_and(|decoded| self.raw(&decoded))
    }

    pub(crate) fn raw_spans(&self, bytes: &[u8], minimum: usize) -> Option<Vec<Range<usize>>> {
        self.with_view(|view| {
            self.budget()
                .spend(|work| view.raw_spans(bytes, minimum, work))
        })
    }

    pub(crate) fn history_spans(&self, text: &str) -> Option<HistoryMatch> {
        self.with_view(|view| self.budget().spend(|work| view.history_spans(text, work)))
    }

    pub(crate) fn rendered_reflects(&self, text: &str, identifier: bool) -> bool {
        !self.budget().credit(text.len())
            || !self.budget().charge(text.len())
            || self.reflects(text.as_bytes(), identifier)
    }

    pub(crate) fn reflects(&self, input: &[u8], identifier: bool) -> bool {
        !self.scan(input, identifier).is_clean()
    }

    pub(crate) fn scan(&self, input: &[u8], identifier: bool) -> Screen {
        let context = if identifier {
            MatchContext::Identifier
        } else {
            MatchContext::Text
        };
        self.scan_context(input, context)
    }

    pub(crate) fn error_text_reflects(&self, text: &str) -> bool {
        !self
            .scan_context(text.as_bytes(), MatchContext::ErrorText)
            .is_clean()
    }

    pub(crate) fn metadata_reflects(&self, text: &str) -> bool {
        !self
            .scan_context(text.as_bytes(), MatchContext::Metadata)
            .is_clean()
    }

    pub(super) fn scan_context(&self, input: &[u8], context: MatchContext) -> Screen {
        self.with_view(|view| Some(scan_forms(input, [0; 4], view, context, self.budget())))
            .unwrap_or(Screen::Indeterminate)
    }
}

fn scan_forms(
    input: &[u8],
    counts: [u8; 4],
    view: &View<'_>,
    context: MatchContext,
    budget: &ScanBudget,
) -> Screen {
    if !budget.charge(1) {
        return Screen::Indeterminate;
    }
    let decoded = counts[3] != 0;
    let strict = matches!(context, MatchContext::Identifier);
    let check_marker = matches!(context, MatchContext::ErrorText | MatchContext::Metadata);
    if !decoded && check_marker {
        if !budget.charge(input.len()) {
            return Screen::Indeterminate;
        }
        if marker::has_credential_marker_bytes(input)
            || matches!(context, MatchContext::ErrorText) && !view.is_empty() && !input.is_ascii()
        {
            return Screen::Reflected;
        }
    } else if view.is_empty() && !check_marker {
        return Screen::Clean;
    }
    let screen = Screen::from_match(budget.spend(|work| view.forms(input, decoded, strict, work)));
    if !screen.is_clean() {
        return screen;
    }
    for step in 0..4 {
        if !budget.charge(input.len()) {
            return Screen::Indeterminate;
        }
        if step != 3 && counts[step] == 2 {
            if transforms(input, step) {
                return Screen::Indeterminate;
            }
            continue;
        }
        let next = match step {
            0 => remove_controls(input),
            1 => json_unescape(input),
            2 => percent_decode(input),
            _ if view.can_decode_base64(input.len(), strict) => {
                decode_base64(input, || budget.charge(input.len()))
            }
            _ => None,
        };
        if let Some(next) = next {
            let mut next_counts = counts;
            next_counts[step] = if step == 3 { 1 } else { counts[step] + 1 };
            let screen = scan_forms(&next, next_counts, view, context, budget);
            if !screen.is_clean() {
                return screen;
            }
        }
    }
    if budget.charge(0) {
        Screen::Clean
    } else {
        Screen::Indeterminate
    }
}

fn transforms(input: &[u8], step: usize) -> bool {
    match step {
        0 => printable_byte_prefix(input) != input.len(),
        1 => {
            let mut rest = input;
            while let Some(offset) = rest.iter().position(|byte| *byte == b'\\') {
                let (decoded, size) = json_escape(&rest[offset..]);
                if decoded.is_some() {
                    return true;
                }
                rest = &rest[offset + size..];
            }
            false
        }
        _ => input.windows(3).any(|part| {
            part[0] == b'%' && hex_digit(part[1]).is_some() && hex_digit(part[2]).is_some()
        }),
    }
}

fn remove_controls(input: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let first = printable_byte_prefix(input);
    if first == input.len() {
        return None;
    }
    let mut output = Zeroizing::new(Vec::with_capacity(input.len()));
    output.extend_from_slice(&input[..first]);
    let mut rest = &input[first + 1..];
    loop {
        let end = printable_byte_prefix(rest);
        output.extend_from_slice(&rest[..end]);
        if end == rest.len() {
            return Some(output);
        }
        rest = &rest[end + 1..];
    }
}

fn decode_base64(input: &[u8], debit_decode: impl FnOnce() -> bool) -> Option<Zeroizing<Vec<u8>>> {
    if input.is_empty() || input.len() % 4 == 1 {
        return None;
    }
    let (mut standard, mut url_safe, mut padded) = (false, false, false);
    for &byte in input {
        match byte {
            b'=' => padded = true,
            b'-' | b'_' => url_safe = true,
            b'+' | b'/' => standard = true,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => {}
            _ => return None,
        }
    }
    if standard && url_safe {
        return None;
    }
    let encoding = match (url_safe, padded) {
        (false, false) => &data_encoding::BASE64_NOPAD,
        (false, true) => &data_encoding::BASE64,
        (true, false) => &data_encoding::BASE64URL_NOPAD,
        (true, true) => &data_encoding::BASE64URL,
    };
    let len = encoding.decode_len(input.len()).ok()?;
    let tail = ((input.len() - 1) / 4) * 4;
    let mut last = Zeroizing::new([0; 3]);
    let tail_len = encoding.decode_len(input.len() - tail).ok()?;
    encoding
        .decode_mut(&input[tail..], &mut last[..tail_len])
        .ok()?;
    if !debit_decode() {
        return None;
    }
    let mut decoded = Zeroizing::new(vec![0; len]);
    let written = encoding.decode_mut(input, &mut decoded).ok()?;
    decoded.truncate(written);
    Some(decoded)
}

fn json_escape(input: &[u8]) -> (Option<char>, usize) {
    let decoded = match input.get(1) {
        Some(b'"') => '"',
        Some(b'\\') => '\\',
        Some(b'/') => '/',
        Some(b'b') => '\x08',
        Some(b'f') => '\x0c',
        Some(b'n') => '\n',
        Some(b'r') => '\r',
        Some(b't') => '\t',
        Some(b'u') => {
            let Some(high) = escaped_code_unit(input) else {
                return (None, 1);
            };
            if (0xd800..=0xdbff).contains(&high) {
                let Some(low) =
                    escaped_code_unit(&input[6..]).filter(|low| (0xdc00..=0xdfff).contains(low))
                else {
                    return (None, 6);
                };
                let point = 0x10000 + ((u32::from(high) - 0xd800) << 10) + u32::from(low) - 0xdc00;
                return (char::from_u32(point), 12);
            }
            return (char::from_u32(u32::from(high)), 6);
        }
        _ => return (None, 1),
    };
    (Some(decoded), 2)
}

fn json_unescape(input: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut index = input.iter().position(|&byte| byte == b'\\')?;
    let mut output = None;
    let mut copied = 0;
    while index < input.len() {
        if input[index] != b'\\' {
            index += 1;
            continue;
        }
        let (decoded, mut size) = json_escape(&input[index..]);
        if decoded.is_none() && size == 6 {
            let repeated = repeated_code_unit_prefix(&input[index..]);
            size = (repeated - size).max(size);
        }
        if let Some(ch) = decoded {
            let buffer =
                output.get_or_insert_with(|| Zeroizing::new(Vec::with_capacity(input.len())));
            buffer.extend_from_slice(&input[copied..index]);
            buffer.extend_from_slice(ch.encode_utf8(Zeroizing::new([0; 4]).as_mut()).as_bytes());
            copied = index + size;
        }
        index += size;
    }
    let mut output = output?;
    output.extend_from_slice(&input[copied..]);
    Some(output)
}

pub(crate) fn percent_decode(input: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut index = input.iter().position(|&byte| byte == b'%')?;
    let mut output = None;
    let mut copied = 0;
    while index + 2 < input.len() {
        if input[index] == b'%'
            && let (Some(a), Some(b)) = (hex_digit(input[index + 1]), hex_digit(input[index + 2]))
        {
            let buffer =
                output.get_or_insert_with(|| Zeroizing::new(Vec::with_capacity(input.len())));
            buffer.extend_from_slice(&input[copied..index]);
            buffer.push((a << 4) | b);
            index += 3;
            copied = index;
        } else {
            index += 1;
        }
    }
    let mut output = output?;
    output.extend_from_slice(&input[copied..]);
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_fast_path_preserves_all_alphabets_and_concatenated_padding() {
        for input in [
            "YQ==Yg==", "YQ==YmNk", "YWI", "//8=", "__8", "Yx", "Ya==", "YQ-_+/",
        ] {
            let old = [
                data_encoding::BASE64,
                data_encoding::BASE64_NOPAD,
                data_encoding::BASE64URL,
                data_encoding::BASE64URL_NOPAD,
            ]
            .iter()
            .find_map(|encoding| encoding.decode(input.as_bytes()).ok());
            let decoded = decode_base64(input.as_bytes(), || true);
            assert_eq!(decoded.as_deref(), old.as_ref());
        }
    }

    #[test]
    fn repeated_transforms_preserve_complete_output() {
        let input = "YQ==YmNk".repeat(BLOCK / 4);
        let expected = data_encoding::BASE64.decode(input.as_bytes()).unwrap();
        assert!(decode_base64(input.as_bytes(), || true).as_deref() == Some(&expected));
        let filtered = b"\x1cxy".repeat(BLOCK);
        assert!(remove_controls(&filtered).as_deref() == Some(&b"xy".repeat(BLOCK)));
    }

    #[test]
    fn json_escape_fast_path_preserves_mixed_and_unpaired_escapes() {
        for (wire, expected) in [
            (br"plain".as_slice(), None),
            (br"\uD800\uD801", None),
            (br"\u0061\uD800\u0062", Some(br"a\uD800b".as_slice())),
            (br"\uD83D\uDE00\n\u0062", Some("😀\nb".as_bytes())),
        ] {
            let decoded = json_unescape(wire);
            assert_eq!(decoded.as_ref().map(|text| text.as_slice()), expected);
        }
    }
}
