use std::io::{self, Write};

use serde_json::ser::Formatter;

use crate::output_number::{self, Style};
use crate::wire::product::response::active_budget;

pub(crate) struct GoMarshal;

impl Formatter for GoMarshal {
    fn write_f64<W: Write + ?Sized>(&mut self, writer: &mut W, number: f64) -> io::Result<()> {
        let text = output_number::f64(number, Style::Json)
            .ok_or_else(|| io::Error::other("invalid quote amount"))?;
        writer.write_all(text.as_bytes())
    }

    fn write_string_fragment<W: Write + ?Sized>(
        &mut self,
        writer: &mut W,
        mut fragment: &str,
    ) -> io::Result<()> {
        while let Some(index) = fragment.find(['<', '>', '&', '\u{2028}', '\u{2029}']) {
            let (prefix, tail) = fragment.split_at(index);
            let ch = tail
                .chars()
                .next()
                .ok_or_else(|| io::Error::other("invalid quote string"))?;
            let escaped =
                html_escape(ch).ok_or_else(|| io::Error::other("invalid quote string"))?;
            writer.write_all(prefix.as_bytes())?;
            writer.write_all(escaped)?;
            fragment = tail
                .get(ch.len_utf8()..)
                .ok_or_else(|| io::Error::other("invalid quote string"))?;
        }
        writer.write_all(fragment.as_bytes())
    }

    fn write_raw_fragment<W: Write + ?Sized>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        if active_budget().is_some_and(|budget| !budget.charge(fragment.len())) {
            return Err(io::Error::other("screened rendering limit"));
        }
        let bytes = fragment.as_bytes();
        let mut start = 0;
        let mut quoted = false;
        let mut escaped = false;
        for (at, ch) in fragment.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            let replacement = match ch {
                '\\' if quoted => {
                    escaped = true;
                    None
                }
                '"' => {
                    quoted = !quoted;
                    None
                }
                ' ' | '\t' | '\r' | '\n' if !quoted => Some(b"".as_slice()),
                _ => html_escape(ch),
            };
            if let Some(replacement) = replacement {
                writer.write_all(&bytes[start..at])?;
                writer.write_all(replacement)?;
                start = at + ch.len_utf8();
            }
        }
        writer.write_all(&bytes[start..])
    }
}

fn html_escape(ch: char) -> Option<&'static [u8]> {
    match ch {
        '<' => Some(br"\u003c"),
        '>' => Some(br"\u003e"),
        '&' => Some(br"\u0026"),
        '\u{2028}' => Some(br"\u2028"),
        '\u{2029}' => Some(br"\u2029"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::GoMarshal;
    use serde::Serialize;
    use serde_json::value::RawValue;

    #[test]
    fn raw_message_preserves_tokens_and_escapes_like_go() {
        let input = concat!(
            "{ \n",
            r#""z" : [ -0, 1.30e+02, "\u003C\/\"<&>", "keep  spaces" ], "#,
            "\"a\" : \"\u{2028}\u{2029}\" \n}\t",
        );
        let raw = serde_json::from_str::<&RawValue>(input).unwrap();
        let mut output = Vec::new();
        raw.serialize(&mut serde_json::Serializer::with_formatter(
            &mut output,
            GoMarshal,
        ))
        .unwrap();
        assert_eq!(
            std::str::from_utf8(&output).unwrap(),
            r#"{"z":[-0,1.30e+02,"\u003C\/\"\u003c\u0026\u003e","keep  spaces"],"a":"\u2028\u2029"}"#
        );
    }
}
