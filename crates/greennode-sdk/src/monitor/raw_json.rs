use crate::wire::product::evidence::{Evidence, OutputMatcher};
use crate::wire::product::response::Screen;
use crate::wire::strict_json::validate;

pub(crate) fn string(bytes: &[u8], index: &mut usize) -> Option<String> {
    let start = *index;
    if bytes.get(*index) != Some(&b'"') {
        return None;
    }
    *index += 1;
    loop {
        match bytes.get(*index).copied()? {
            b'\\' => *index = index.checked_add(2)?,
            b'"' => {
                *index += 1;
                break;
            }
            _ => *index += 1,
        }
    }
    let normalized = crate::model::wire::go_json(bytes.get(start..*index)?);
    serde_json::from_str(&normalized).ok()
}

pub(crate) fn number(bytes: &[u8], index: &mut usize) -> Option<usize> {
    let start = *index;
    while bytes
        .get(*index)
        .is_some_and(|byte| matches!(byte, b'-' | b'+' | b'0'..=b'9' | b'.' | b'e' | b'E'))
    {
        *index += 1;
    }
    (*index > start).then_some(*index - start)
}

pub(crate) fn redact(raw: &str, evidence: &Evidence) -> Option<String> {
    validate(raw.as_bytes(), &[], raw.len()).ok()?;
    let mut walker = Walker {
        raw,
        index: 0,
        matcher: evidence.output_matcher(raw.len()),
        edits: Vec::new(),
    };
    walker.value(true)?;
    walker.space();
    if walker.index != raw.len() {
        return None;
    }
    walker.edits.sort_by_key(|edit| (edit.0, edit.1));
    let mut output = String::new();
    let mut previous = 0;
    for (start, end, replace) in walker.edits {
        if start < previous {
            if replace {
                return None;
            }
            previous = previous.max(end);
            continue;
        }
        output.push_str(raw.get(previous..start)?);
        if replace {
            output.push_str("\"<redacted>\"");
        }
        previous = end;
    }
    output.push_str(raw.get(previous..)?);
    Some(output)
}

fn reflected(screen: Screen) -> Option<bool> {
    match screen {
        Screen::Indeterminate => None,
        clean if clean.is_clean() => Some(false),
        _ => Some(true),
    }
}

struct Walker<'a> {
    raw: &'a str,
    index: usize,
    matcher: OutputMatcher<'a>,
    edits: Vec<(usize, usize, bool)>,
}

impl Walker<'_> {
    fn space(&mut self) {
        while self
            .raw
            .as_bytes()
            .get(self.index)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.index += 1;
        }
    }

    fn value(&mut self, screen: bool) -> Option<()> {
        self.space();
        let start = self.index;
        let matched = match *self.raw.as_bytes().get(self.index)? {
            b'{' => return self.object(screen),
            b'[' => return self.array(screen),
            b'"' => {
                let text = string(self.raw.as_bytes(), &mut self.index)?;
                screen && reflected(self.matcher.text(&text))?
            }
            b'-' | b'0'..=b'9' => {
                number(self.raw.as_bytes(), &mut self.index)?;
                screen && reflected(self.matcher.number(self.raw.get(start..self.index)?))?
            }
            b't' | b'f' | b'n' => {
                while self
                    .raw
                    .as_bytes()
                    .get(self.index)
                    .is_some_and(u8::is_ascii_alphabetic)
                {
                    self.index += 1;
                }
                screen && reflected(self.matcher.text(self.raw.get(start..self.index)?))?
            }
            _ => return None,
        };
        if matched {
            if reflected(self.matcher.text("<redacted>"))? {
                return None;
            }
            self.edits.push((start, self.index, true));
        }
        Some(())
    }

    fn array(&mut self, screen: bool) -> Option<()> {
        self.index += 1;
        self.space();
        if self.raw.as_bytes().get(self.index) == Some(&b']') {
            self.index += 1;
            return Some(());
        }
        loop {
            self.value(screen)?;
            self.space();
            match self.raw.as_bytes().get(self.index)? {
                b',' => self.index += 1,
                b']' => {
                    self.index += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }

    fn object(&mut self, screen: bool) -> Option<()> {
        self.index += 1;
        let initial = self.index;
        let mut last_kept_end = None;
        self.space();
        if self.raw.as_bytes().get(self.index) == Some(&b'}') {
            self.index += 1;
            return Some(());
        }
        loop {
            self.space();
            let key_start = self.index;
            let key = string(self.raw.as_bytes(), &mut self.index)?;
            let drop = screen && reflected(self.matcher.text(&key))?;
            self.space();
            if self.raw.as_bytes().get(self.index) != Some(&b':') {
                return None;
            }
            self.index += 1;
            self.value(screen && !drop)?;
            let value_end = self.index;
            if !drop {
                last_kept_end = Some(value_end);
            }
            self.space();
            match self.raw.as_bytes().get(self.index)? {
                b',' => {
                    self.index += 1;
                    if drop {
                        self.edits.push((key_start, self.index, false));
                    }
                }
                b'}' => {
                    if drop {
                        self.edits
                            .push((last_kept_end.unwrap_or(initial), value_end, false));
                    }
                    self.index += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::redact;
    use crate::Secret;
    use crate::wire::product::evidence::Evidence;

    #[test]
    fn numeric_integer_screens_exact_and_rounded_spellings() {
        for secret in ["9007199254740992", "9007199254740993"] {
            let mut evidence = Evidence::new();
            evidence.add_secret(&Secret::new(secret));
            assert_eq!(
                redact(r#"{"amount":9007199254740993}"#, &evidence).as_deref(),
                Some(r#"{"amount":"<redacted>"}"#)
            );
        }
    }

    #[test]
    fn numeric_exponent_is_screened_as_rendered_output() {
        let mut evidence = Evidence::new();
        evidence.add_secret(&Secret::new("100000"));
        assert_eq!(
            redact(r#"{"amount":1e5,"keep":1e4}"#, &evidence).as_deref(),
            Some(r#"{"amount":"<redacted>","keep":1e4}"#)
        );
    }

    #[test]
    fn reflected_keys_are_removed_at_every_object_position() {
        let mut evidence = Evidence::new();
        evidence.add_secret(&Secret::new("secret-token"));
        for (raw, expected) in [
            (r#"{"secret-token":1,"keep":1e5}"#, r#"{"keep":1e5}"#),
            (r#"{"keep":1e5,"secret-token":1}"#, r#"{"keep":1e5}"#),
            (r#"{"secret-token":1,"secret-token2":2}"#, r#"{}"#),
            (r#"[{"keep":0.10,"secret-token":3}]"#, r#"[{"keep":0.10}]"#),
        ] {
            assert_eq!(redact(raw, &evidence).as_deref(), Some(expected));
        }
    }

    #[test]
    fn reflected_key_removes_entry_without_renaming() {
        let mut evidence = Evidence::new();
        evidence.add_secret(&Secret::new("secret-token"));
        let raw = r#"{"keep":1e5,"secret-token":{"value":7},"<redacted>":0.10}"#;
        let safe = redact(raw, &evidence).unwrap();
        assert_eq!(safe.matches("\"<redacted>\"").count(), 1);
        assert!(!safe.contains("secret-token"));
        let value: serde_json::Value = serde_json::from_str(&safe).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 2);
        assert_eq!(value["<redacted>"], 0.1);
        assert!(safe.contains("1e5"));
        assert!(safe.contains("0.10"));
    }
}
