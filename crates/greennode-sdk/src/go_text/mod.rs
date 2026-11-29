mod html;
mod quote;
mod tables;
#[cfg(test)]
mod tests;

pub(crate) use html::unescape_html;
pub(crate) use quote::go_quote;

pub(crate) fn credential_key_byte(ch: char) -> Option<u8> {
    if ch.is_ascii() {
        return ch.is_ascii_alphanumeric().then(|| go_lower_char(ch) as u8);
    }
    tables::is_letter_or_digit(ch).then(|| go_lower_ascii(ch).unwrap_or(0))
}

#[expect(
    clippy::disallowed_methods,
    reason = "security.md and sdk-screening.md preserve full-lowercase credential screening"
)]
pub fn credential_key_forms(
    bytes: &[u8],
) -> (zeroize::Zeroizing<String>, zeroize::Zeroizing<String>) {
    let mut full = zeroize::Zeroizing::new(String::with_capacity(bytes.len()));
    let mut folded = zeroize::Zeroizing::new(String::with_capacity(bytes.len()));
    for chunk in bytes.utf8_chunks() {
        full.extend(
            chunk
                .valid()
                .chars()
                .flat_map(char::to_lowercase)
                .filter(char::is_ascii_alphanumeric),
        );
        folded.extend(
            chunk
                .valid()
                .chars()
                .map(go_lower_char)
                .map(go_simple_fold)
                .map(go_lower_char)
                .filter(char::is_ascii_alphanumeric),
        );
    }
    (full, folded)
}

pub(crate) fn go_simple_fold(ch: char) -> char {
    tables::simple_fold(ch)
}

pub(crate) fn go_lower_ascii(ch: char) -> Option<u8> {
    let lower = go_lower_char(ch);
    lower.is_ascii().then_some(lower as u8)
}

#[expect(
    clippy::disallowed_methods,
    reason = "Go strings.ToLower lowercases ASCII directly"
)]
pub(crate) fn go_lower_char(ch: char) -> char {
    if ch.is_ascii() {
        ch.to_ascii_lowercase()
    } else {
        tables::simple_lowercase(ch)
    }
}

pub fn go_lower(text: &str) -> String {
    text.chars().map(go_lower_char).collect()
}

pub fn go_equal_fold(left: &str, right: &str) -> bool {
    left.chars()
        .map(go_simple_fold)
        .eq(right.chars().map(go_simple_fold))
}

#[expect(
    clippy::disallowed_methods,
    reason = "Go strings.ToUpper uses ASCII uppercasing for ASCII input"
)]
pub fn go_upper(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_uppercase();
    }
    text.chars()
        .map(|ch| {
            if ch.is_ascii() {
                ch.to_ascii_uppercase()
            } else {
                tables::simple_uppercase(ch)
            }
        })
        .collect()
}

pub(crate) fn ascii_lowercase_for_key(ch: char) -> char {
    go_lower_ascii(ch).map_or(ch, char::from)
}
