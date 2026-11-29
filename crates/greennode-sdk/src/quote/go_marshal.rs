use std::io::{self, Write};

use serde_json::ser::Formatter;

use crate::output_number::{self, Style};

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
            let escaped = match ch {
                '<' => br"\u003c",
                '>' => br"\u003e",
                '&' => br"\u0026",
                '\u{2028}' => br"\u2028",
                '\u{2029}' => br"\u2029",
                _ => return Err(io::Error::other("invalid quote string")),
            };
            writer.write_all(prefix.as_bytes())?;
            writer.write_all(escaped)?;
            fragment = tail
                .get(ch.len_utf8()..)
                .ok_or_else(|| io::Error::other("invalid quote string"))?;
        }
        writer.write_all(fragment.as_bytes())
    }
}
