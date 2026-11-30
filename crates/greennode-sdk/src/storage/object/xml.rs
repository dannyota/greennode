mod document;

use document::{Document, Mode};
use quick_xml::{escape, events::Event};

#[cfg(test)]
pub(super) fn visit_document(
    raw: &[u8],
    limit: usize,
    roots: &[&str],
    mut visit: impl FnMut(Event<'_>) -> Result<(), ()>,
) -> Result<(), ()> {
    let mut document = Document::new(raw, limit, Mode::Document(roots)).ok_or(())?;
    loop {
        let event = document.next()?;
        if matches!(event, Event::Eof) {
            return Ok(());
        }
        visit(event)?;
    }
}

const MAX_ERROR_BYTES: usize = 64 * 1024;

pub(super) fn error_code(raw: &[u8]) -> Option<&'static str> {
    let mut reader = Document::new(raw, MAX_ERROR_BYTES, Mode::Error)?;
    let mut depth = 0;
    let mut root = false;
    let mut code_seen = false;
    let mut code_open = false;
    let mut code = String::new();
    loop {
        match reader.next().ok()? {
            Event::Start(tag) => {
                let local = tag.local_name();
                if depth == 0 {
                    if root || local.as_ref() != "Error" {
                        return None;
                    }
                    root = true;
                }
                if code_open {
                    return None;
                }
                if depth == 1 && local.as_ref() == "Code" {
                    if code_seen {
                        return None;
                    }
                    code_seen = true;
                    code_open = true;
                }
                depth += 1;
            }
            Event::End(_) => {
                if depth == 2 {
                    code_open = false;
                }
                depth -= 1;
            }
            Event::Text(value) => append(&mut code, &value.xml10_content(), code_open)?,
            Event::CData(value) => append(&mut code, &value.xml10_content(), code_open)?,
            Event::GeneralRef(value) => {
                let mut encoded = String::from("&");
                encoded.push_str(&value.xml10_content());
                encoded.push(';');
                append(&mut code, &escape::unescape(&encoded).ok()?, code_open)?;
            }
            Event::Comment(_) | Event::PI(_) | Event::Decl(_) => {}
            Event::Eof if root && depth == 0 => break,
            _ => return None,
        }
    }
    known_code(&code)
}

pub(super) fn known_code(code: &str) -> Option<&'static str> {
    [
        "AccessDenied",
        "InvalidAccessKeyId",
        "SignatureDoesNotMatch",
        "RequestTimeTooSkewed",
        "NoSuchBucket",
        "NoSuchKey",
        "PreconditionFailed",
        "SlowDown",
        "InternalError",
        "ServiceUnavailable",
        "NotImplemented",
    ]
    .into_iter()
    .find(|candidate| *candidate == code)
}

fn append(code: &mut String, text: &str, code_open: bool) -> Option<()> {
    if code_open {
        if text.len() > 64_usize.saturating_sub(code.len()) {
            return None;
        }
        code.push_str(text);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_requires_a_supported_xml_declaration() {
        for decl in [r#"version="1.0" encoding="ISO-8859-1""#, r#"version="1.1""#] {
            let raw = format!("<?xml {decl}?><Error><Code>NoSuchBucket</Code></Error>");
            assert!(error_code(raw.as_bytes()).is_none());
        }
    }

    #[test]
    fn error_code_is_bounded_and_only_accepts_single_known_code() {
        for valid in [
            b"<?xml version=\"1.0\"?><Error><Code>NoSuchBucket</Code></Error>".as_slice(),
            b"<Error><Code>NoSuchBuc&#107;et</Code><Message>ignored</Message></Error>",
        ] {
            assert_eq!(error_code(valid), Some("NoSuchBucket"));
        }
        for invalid in [
            b"<Error><Code>NoSuchBucket</Code><Code>AccessDenied</Code></Error>".as_slice(),
            b"<Error><Code>NoSuchBucket</Code></Error><Error/>",
            b"<!DOCTYPE Error [<!ENTITY code 'NoSuchBucket'>]><Error><Code>&code;</Code></Error>",
            b"<Error><Code>&unknown;</Code></Error>",
            b"<Error><Code>ServiceText</Code></Error>",
            b"<Error><Code>NoSuchBucket</Code></Wrong>",
        ] {
            assert!(error_code(invalid).is_none());
        }
        let mut large = vec![b' '; MAX_ERROR_BYTES];
        large.extend_from_slice(b"<Error><Code>NoSuchBucket</Code></Error>");
        assert!(error_code(&large).is_none());
    }
}

#[cfg(test)]
mod documents {
    use super::*;

    #[test]
    fn document_rejects_equivalent_namespace_spellings_on_duplicate_attributes() {
        let raw = br#"<Result xmlns:p="urn:&#97;" xmlns:q="urn:&#x61;"><Child p:a="1" q:a="2"/></Result>"#;
        assert!(visit_document(raw, raw.len(), &["Result"], |_| Ok(())).is_err());
    }

    #[test]
    fn document_accepts_equivalent_s3_root_namespace_spelling() {
        let raw = br#"<s:Result xmlns:s="http:&#47;/s3.amazonaws.com/doc/2006-03-01/"/>"#;
        assert!(visit_document(raw, raw.len(), &["Result"], |_| Ok(())).is_ok());
    }

    #[test]
    fn document_validation_matches_baseline_bounds_and_namespaces() {
        let permitted = ["Result", "Error"];
        let check =
            |raw: &str, limit| visit_document(raw.as_bytes(), limit, &permitted, |_| Ok(()));
        for valid in [
            "<!--first--><Result><!--last--></Result>\r\n",
            r#"<?xml version='1.0' encoding="uTf-8" standalone='no'?><Result/>"#,
            r#"<s:Result xmlns:s="http://s3.amazonaws.com/doc/2006-03-01/" a="x" s:a="y">&amp;&#x41;</s:Result>"#,
            r#"<Result xmlns:p="urn:one" xmlns:q="urn:one"><Child xmlns:q="urn:two" p:a="1" q:a="2"/></Result>"#,
        ] {
            assert!(check(valid, valid.len()).is_ok());
            assert!(check(valid, valid.len() - 1).is_err());
        }
        for invalid in [
            "<Result/>\u{a0}",
            "<Result><1wrong/></Result>",
            "<Result/><Error/>",
            "<Result>&#0;</Result>",
            "<Result>&unknown;</Result>",
            "<Result><?other x?></Result>",
            "<p:Result/>",
            r#"<Result xmlns="urn:wrong"/>"#,
            r#"<Result xmlns:p="urn:a" xmlns:q="urn:a"><Child p:a="1" q:a="2"/></Result>"#,
            r#"<Result xmlns:p="urn:a" xmlns:p="urn:a"/>"#,
            r#"<?xml version="1.0"encoding="UTF-8"?><Result/>"#,
            r#"<?xml version="1.0" standalone="no" encoding="UTF-8"?><Result/>"#,
            r#" <?xml version="1.0"?><Result/>"#,
            r#"<!DOCTYPE Result [<!ENTITY example 'x'>]><Result>&example;</Result>"#,
        ] {
            assert!(check(invalid, invalid.len()).is_err());
        }
        for depth in [16, 17] {
            let body = format!(
                "<Result>{}{}</Result>",
                "<Child>".repeat(depth - 1),
                "</Child>".repeat(depth - 1)
            );
            assert_eq!(check(&body, body.len()).is_ok(), depth == 16);
        }
    }
}

pub(super) struct Fields<'a> {
    document: Document<'a>,
    namespace: String,
}

pub(super) struct Element {
    pub(super) name: String,
    pub(super) same_namespace: bool,
}

impl<'a> Fields<'a> {
    pub(super) fn open(
        raw: &'a [u8],
        limit: usize,
        roots: &'a [&'a str],
    ) -> Result<(Self, String), ()> {
        let mut document = Document::new(raw, limit, Mode::Document(roots)).ok_or(())?;
        loop {
            match document.next()? {
                Event::Start(root) => {
                    let namespace = document.namespace(root.name())?.into_owned();
                    return Ok((
                        Self {
                            document,
                            namespace,
                        },
                        root.local_name().as_ref().to_owned(),
                    ));
                }
                Event::Eof => return Err(()),
                _ => {}
            }
        }
    }

    pub(super) fn next(&mut self) -> Result<Option<Element>, ()> {
        loop {
            match self.document.next()? {
                Event::Start(tag) => {
                    return Ok(Some(Element {
                        name: tag.local_name().as_ref().to_owned(),
                        same_namespace: self.document.namespace(tag.name())? == self.namespace,
                    }));
                }
                Event::End(_) => return Ok(None),
                Event::Comment(_) => {}
                event => {
                    if !text(&event)?
                        .chars()
                        .all(|ch| matches!(ch, ' ' | '\t' | '\r' | '\n'))
                    {
                        return Err(());
                    }
                }
            }
        }
    }

    pub(super) fn finish(&mut self) -> Result<(), ()> {
        while !matches!(self.document.next()?, Event::Eof) {}
        Ok(())
    }

    pub(super) fn skip(&mut self) -> Result<(), ()> {
        let mut depth = 1;
        while depth != 0 {
            match self.document.next()? {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth -= 1,
                Event::Eof => return Err(()),
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn scalar(&mut self, bound: usize) -> Result<String, ()> {
        let mut scalar = String::new();
        loop {
            match self.document.next()? {
                Event::End(_) => return Ok(scalar),
                Event::Start(_) => return Err(()),
                Event::Comment(_) => {}
                event if scalar.len() <= bound => {
                    let value = text(&event)?;
                    let remaining = bound - scalar.len();
                    if value.len() <= remaining {
                        scalar.push_str(&value);
                    } else {
                        scalar.clear();
                        scalar.extend(std::iter::repeat_n('\0', bound + 1));
                    }
                }
                _ => {}
            }
        }
    }
}

fn text<'a>(event: &'a Event<'_>) -> Result<std::borrow::Cow<'a, str>, ()> {
    match event {
        Event::Text(value) => Ok(value.xml10_content()),
        Event::CData(value) => Ok(value.xml10_content()),
        Event::GeneralRef(value) => {
            let encoded = format!("&{};", value.xml10_content());
            Ok(escape::unescape(&encoded)
                .map_err(|_| ())?
                .into_owned()
                .into())
        }
        _ => Err(()),
    }
}
