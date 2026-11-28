use crate::wire::product::evidence::{Evidence, identifier_key};
use crate::wire::product::response::{BodyMatcher, Screen};
use serde_json::value::RawValue;
use std::{collections::HashSet, ops::Range};

const REPLACEMENT: &str = "<redacted>";

pub(super) struct Role {
    pub(super) kept: bool,
    pub(super) identifier: bool,
}

pub(super) enum Token<'a> {
    Text(String),
    Number(&'a str),
    Literal(&'a str),
}

pub(super) trait Projection {
    type Item;
    type Array: Default;
    type Object;
    type Key;

    fn scalar(&mut self, token: Token<'_>, span: Range<usize>, role: &Role) -> Option<Self::Item>;
    fn push(&mut self, array: &mut Self::Array, item: Self::Item);
    fn finish_array(&mut self, array: Self::Array) -> Self::Item;
    fn object(&mut self, start: usize) -> Self::Object;
    fn key(&mut self, key: String, start: usize, role: &Role) -> Option<(Self::Key, Role)>;
    fn insert(
        &mut self,
        object: &mut Self::Object,
        key: Self::Key,
        item: Self::Item,
        end: usize,
        comma_end: Option<usize>,
    );
    fn finish_object(&mut self, object: Self::Object) -> Self::Item;
}

pub(super) fn walk<P: Projection>(raw: &str, projection: &mut P) -> Option<P::Item> {
    let mut walker = Walker {
        raw,
        at: 0,
        projection,
    };
    let value = walker.value(
        &Role {
            kept: true,
            identifier: false,
        },
        0,
    )?;
    walker.space();
    (walker.at == raw.len()).then_some(value)
}

struct Walker<'a, 'p, P> {
    raw: &'a str,
    at: usize,
    projection: &'p mut P,
}

impl<P: Projection> Walker<'_, '_, P> {
    fn space(&mut self) {
        while self
            .raw
            .as_bytes()
            .get(self.at)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.at += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        self.space();
        let found = self.raw.as_bytes().get(self.at) == Some(&byte);
        self.at += usize::from(found);
        found
    }

    fn string(&mut self) -> Option<String> {
        let start = self.at;
        if !self.eat(b'"') {
            return None;
        }
        loop {
            match self.raw.as_bytes().get(self.at).copied()? {
                b'\\' => self.at = self.at.checked_add(2)?,
                b'"' => {
                    self.at += 1;
                    break;
                }
                _ => self.at += 1,
            }
        }
        let normalized = crate::model::wire::go_json(self.raw.as_bytes().get(start..self.at)?);
        serde_json::from_str(&normalized).ok()
    }

    fn value(&mut self, role: &Role, depth: usize) -> Option<P::Item> {
        self.space();
        let start = self.at;
        let token = match *self.raw.as_bytes().get(start)? {
            b'{' if depth < 128 => return self.object(role, depth + 1),
            b'[' if depth < 128 => return self.array(role, depth + 1),
            b'"' => Token::Text(self.string()?),
            b'-' | b'0'..=b'9' => {
                while self.raw.as_bytes().get(self.at).is_some_and(|byte| {
                    matches!(byte, b'-' | b'+' | b'0'..=b'9' | b'.' | b'e' | b'E')
                }) {
                    self.at += 1;
                }
                Token::Number(self.raw.get(start..self.at)?)
            }
            b't' | b'f' | b'n' => {
                let end = start
                    + if self.raw.as_bytes().get(start) == Some(&b'f') {
                        5
                    } else {
                        4
                    };
                let text = self.raw.get(start..end)?;
                if !matches!(text, "true" | "false" | "null") {
                    return None;
                }
                self.at = end;
                Token::Literal(text)
            }
            _ => return None,
        };
        self.projection.scalar(token, start..self.at, role)
    }

    fn array(&mut self, role: &Role, depth: usize) -> Option<P::Item> {
        self.at += 1;
        let mut array = P::Array::default();
        if !self.eat(b']') {
            loop {
                let value = self.value(role, depth)?;
                self.projection.push(&mut array, value);
                if self.eat(b']') {
                    break;
                }
                if !self.eat(b',') {
                    return None;
                }
            }
        }
        Some(self.projection.finish_array(array))
    }

    fn object(&mut self, role: &Role, depth: usize) -> Option<P::Item> {
        self.at += 1;
        let mut object = self.projection.object(self.at);
        let mut keys = HashSet::new();
        if !self.eat(b'}') {
            loop {
                self.space();
                let start = self.at;
                let key = self.string()?;
                if !keys.insert(key.clone()) || !self.eat(b':') {
                    return None;
                }
                let (key, child) = self.projection.key(key, start, role)?;
                let value = self.value(&child, depth)?;
                let end = self.at;
                if self.eat(b'}') {
                    self.projection.insert(&mut object, key, value, end, None);
                    break;
                }
                if !self.eat(b',') {
                    return None;
                }
                self.projection
                    .insert(&mut object, key, value, end, Some(self.at));
            }
        }
        Some(self.projection.finish_object(object))
    }
}

pub(super) fn redact(raw: &str, evidence: &Evidence) -> Option<String> {
    let matcher = BodyMatcher::new(evidence.credentials(), raw.len());
    if !matcher.budget().charge(raw.len().saturating_mul(4)) {
        return None;
    }
    serde_json::from_str::<&RawValue>(raw).ok()?;
    let mut projection = Redaction {
        matcher: &matcher,
        edits: Vec::new(),
    };
    walk(raw, &mut projection)?;
    let mut output = String::new();
    let mut previous = 0;
    for (start, end, replacement) in projection.edits {
        output.push_str(raw.get(previous..start)?);
        if let Some(replacement) = replacement {
            if !matcher.budget().charge(replacement.len() + 2) {
                return None;
            }
            output.push('"');
            output.push_str(replacement);
            output.push('"');
        }
        previous = end;
    }
    output.push_str(raw.get(previous..)?);
    matcher
        .scan(output.as_bytes(), false)
        .is_clean()
        .then_some(output)
}

fn reflected(screen: Screen) -> Option<bool> {
    match screen {
        Screen::Indeterminate => None,
        other => Some(!other.is_clean()),
    }
}

struct Redaction<'a> {
    matcher: &'a BodyMatcher<'a>,
    edits: Vec<(usize, usize, Option<&'static str>)>,
}

struct ObjectRedaction {
    last_kept_end: usize,
    after_last_kept: usize,
}

impl Redaction<'_> {
    fn screen_number(&self, text: &str, identifier: bool) -> Screen {
        let raw = self.matcher.scan(text.as_bytes(), identifier);
        if !raw.is_clean() {
            return raw;
        }
        if !self.matcher.budget().charge(text.len()) {
            return Screen::Indeterminate;
        }
        let Ok(number) = text.parse::<f64>() else {
            return Screen::Indeterminate;
        };
        if !number.is_finite() {
            return Screen::Clean;
        }
        crate::output_number::rendered_screen(number, |spelling| {
            self.matcher.scan(spelling.as_bytes(), identifier)
        })
    }
}

impl Projection for Redaction<'_> {
    type Item = ();
    type Array = ();
    type Object = ObjectRedaction;
    type Key = Option<usize>;

    fn scalar(&mut self, token: Token<'_>, span: Range<usize>, role: &Role) -> Option<()> {
        if !role.kept {
            return Some(());
        }
        let (screen, replacement) = match token {
            Token::Text(text) if super::withholds_credential_key(&text) => {
                (Screen::Clean, Some(super::GO_REDACTED))
            }
            Token::Text(text) => (self.matcher.scan(text.as_bytes(), role.identifier), None),
            Token::Number(text) => (self.screen_number(text, role.identifier), None),
            Token::Literal(text) => (self.matcher.scan(text.as_bytes(), false), None),
        };
        let replacement = if reflected(screen)? {
            Some(REPLACEMENT)
        } else {
            replacement
        };
        if let Some(replacement) = replacement {
            if !self
                .matcher
                .scan(replacement.as_bytes(), role.identifier)
                .is_clean()
            {
                return None;
            }
            self.edits.push((span.start, span.end, Some(replacement)));
        }
        Some(())
    }

    fn push(&mut self, _: &mut (), _: ()) {}

    fn finish_array(&mut self, _: ()) {}

    fn object(&mut self, start: usize) -> ObjectRedaction {
        ObjectRedaction {
            last_kept_end: start,
            after_last_kept: self.edits.len(),
        }
    }

    fn key(&mut self, key: String, start: usize, role: &Role) -> Option<(Self::Key, Role)> {
        let drop = role.kept
            && (reflected(self.matcher.scan(key.as_bytes(), role.identifier))?
                || super::withholds_credential_key(&key));
        Some((
            drop.then_some(start),
            Role {
                kept: role.kept && !drop,
                identifier: role.identifier || identifier_key(&key),
            },
        ))
    }

    fn insert(
        &mut self,
        object: &mut ObjectRedaction,
        dropped: Self::Key,
        _: (),
        end: usize,
        comma_end: Option<usize>,
    ) {
        if let Some(start) = dropped {
            if let Some(comma_end) = comma_end {
                self.edits.push((start, comma_end, None));
            } else {
                self.edits.truncate(object.after_last_kept);
                self.edits.push((object.last_kept_end, end, None));
            }
        } else {
            object.last_kept_end = end;
            object.after_last_kept = self.edits.len();
        }
    }

    fn finish_object(&mut self, _: ObjectRedaction) {}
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
            assert!(
                redact(r#"{"amount":9007199254740993}"#, &evidence).as_deref()
                    == Some(r#"{"amount":"<redacted>"}"#),
                "Log.Filter.amount"
            );
        }
    }

    #[test]
    fn numeric_exponent_is_screened_as_rendered_output() {
        let mut evidence = Evidence::new();
        evidence.add_secret(&Secret::new("100000"));
        assert!(
            redact(r#"{"amount":1e5,"keep":1e4}"#, &evidence).as_deref()
                == Some(r#"{"amount":"<redacted>","keep":1e4}"#),
            "Log.Filter.amount"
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
            assert!(
                redact(raw, &evidence).as_deref() == Some(expected),
                "Log.Filter key"
            );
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
