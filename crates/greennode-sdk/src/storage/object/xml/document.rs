use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use quick_xml::{
    NsReader, XmlVersion,
    escape::unescape,
    events::{BytesDecl, BytesStart, BytesText, Event},
    name::{NamespaceResolver, QName, ResolveResult},
};

const S3_NAMESPACE: &str = "http://s3.amazonaws.com/doc/2006-03-01/";
const MAX_DEPTH: usize = 16;

#[derive(Clone, Copy)]
pub(super) enum Mode<'a> {
    Document(&'a [&'a str]),
    Error,
}

pub(super) struct Document<'a> {
    reader: NsReader<&'a [u8]>,
    mode: Mode<'a>,
    depth: usize,
    root: bool,
    started: bool,
}

impl<'a> Document<'a> {
    pub(super) fn new(raw: &'a [u8], limit: usize, mode: Mode<'a>) -> Option<Self> {
        if raw.len() > limit || std::str::from_utf8(raw).is_err() {
            return None;
        }
        let mut reader = NsReader::from_reader(raw);
        reader.config_mut().expand_empty_elements = true;
        reader.config_mut().check_comments = true;
        Some(Self {
            reader,
            mode,
            depth: 0,
            root: false,
            started: false,
        })
    }

    pub(super) fn next(&mut self) -> Result<Event<'a>, ()> {
        let event = self.reader.read_event().map_err(|_| ())?;
        let strict = matches!(self.mode, Mode::Document(_));
        match &event {
            Event::Start(tag) => {
                if strict && self.depth == MAX_DEPTH {
                    return Err(());
                }
                let resolver = self.reader.resolver();
                let (namespace, name) = resolver.resolve_element(tag.name());
                if strict
                    && (matches!(namespace, ResolveResult::Unknown(_)) || !valid_name(tag.name()))
                {
                    return Err(());
                }
                if self.depth == 0 {
                    if self.root {
                        return Err(());
                    }
                    let allowed = match self.mode {
                        Mode::Error => name.as_ref() == "Error",
                        Mode::Document(roots) => {
                            roots.contains(&name.as_ref())
                                && matches!(namespace_name(namespace)?.as_ref(), "" | S3_NAMESPACE)
                        }
                    };
                    if !allowed {
                        return Err(());
                    }
                    self.root = true;
                }
                attributes(tag, resolver, strict)?;
                self.depth += 1;
            }
            Event::End(_) => self.depth = self.depth.checked_sub(1).ok_or(())?,
            Event::Text(text) => self.text(&text.xml10_content(), strict)?,
            Event::CData(text) => self.text(&text.xml10_content(), strict)?,
            Event::GeneralRef(reference) => {
                let ch = if let Some(ch) = reference.resolve_char_ref().map_err(|_| ())? {
                    ch
                } else {
                    match reference.as_ref() {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "apos" => '\'',
                        "quot" => '"',
                        _ => return Err(()),
                    }
                };
                self.text(ch.encode_utf8(&mut [0; 4]), strict)?;
            }
            Event::Comment(_) => {}
            Event::Decl(decl) if strict && !self.started && valid_declaration(decl) => {}
            Event::Decl(decl) if !strict && supported_error_declaration(decl) => {}
            Event::PI(_) if !strict => {}
            Event::Eof if self.root && self.depth == 0 => {}
            _ => return Err(()),
        }
        self.started = true;
        Ok(event)
    }

    pub(super) fn namespace(&self, name: QName<'_>) -> Result<Cow<'_, str>, ()> {
        namespace_name(self.reader.resolver().resolve_element(name).0)
    }

    fn text(&self, text: &str, strict: bool) -> Result<(), ()> {
        if !text.chars().all(valid_character)
            || (self.depth == 0
                && if strict {
                    !text.chars().all(xml_space)
                } else {
                    !text.trim().is_empty()
                })
        {
            return Err(());
        }
        Ok(())
    }
}

fn attributes(tag: &BytesStart<'_>, resolver: &NamespaceResolver, strict: bool) -> Result<(), ()> {
    let mut names = HashSet::new();
    let mut prefixes = HashMap::new();
    let mut namespaces = HashMap::new();
    for attr in tag.attributes() {
        let attr = attr.map_err(|_| ())?;
        let value = attr
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|_| ())?;
        if !value.chars().all(valid_character) {
            return Err(());
        }
        if !strict {
            continue;
        }
        if !valid_name(attr.key) {
            return Err(());
        }
        if attr.key.as_namespace_binding().is_some() {
            continue;
        }
        let local = attr.key.local_name();
        let prefix = attr.key.prefix();
        let namespace = match prefixes.entry(prefix) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let (resolved, _) = resolver.resolve_attribute(attr.key);
                let next_id = namespaces.len();
                let id = *namespaces
                    .entry(namespace_name(resolved)?)
                    .or_insert(next_id);
                *entry.insert(id)
            }
        };
        if !names.insert((namespace, local)) {
            return Err(());
        }
    }
    Ok(())
}

fn namespace_name(resolved: ResolveResult<'_>) -> Result<Cow<'_, str>, ()> {
    let raw = match resolved {
        ResolveResult::Unbound => return Ok(Cow::Borrowed("")),
        ResolveResult::Bound(namespace) => namespace.into_inner(),
        ResolveResult::Unknown(_) => return Err(()),
    };
    let content = BytesText::from_escaped(raw).xml10_content();
    match content {
        Cow::Borrowed(text) => unescape(text).map_err(|_| ()),
        Cow::Owned(text) => unescape(&text)
            .map(|value| Cow::Owned(value.into_owned()))
            .map_err(|_| ()),
    }
}

fn name_start(ch: char) -> bool {
    matches!(ch, 'A'..='Z' | '_' | 'a'..='z' | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}'
        | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}'
        | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}'
        | '\u{3001}'..='\u{d7ff}' | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}'
        | '\u{10000}'..='\u{effff}')
}

fn valid_name(name: QName<'_>) -> bool {
    let valid = |part: &str| {
        let mut chars = part.chars();
        chars.next().is_some_and(name_start)
            && chars.all(|ch| {
                name_start(ch)
                    || matches!(ch,
            '-' | '.' | '0'..='9' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
            })
    };
    name.prefix().is_none_or(|prefix| valid(prefix.as_ref())) && valid(name.local_name().as_ref())
}

fn valid_character(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
}

fn xml_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

fn supported_error_declaration(decl: &BytesDecl<'_>) -> bool {
    let value = |field| {
        decl.match_indices(field).find_map(|(offset, field)| {
            let tail = decl.get(offset + field.len()..)?;
            let quote = tail.chars().next().filter(|ch| matches!(ch, '\'' | '"'))?;
            tail.strip_prefix(quote)?
                .split_once(quote)
                .map(|(value, _)| value)
        })
    };
    matches!(value("version="), None | Some("" | "1.0"))
        && value("encoding=").is_none_or(|encoding| {
            encoding.is_empty() || crate::go_text::go_equal_fold(encoding, "UTF-8")
        })
}

fn valid_declaration(decl: &BytesDecl<'_>) -> bool {
    let Some(rest) = decl.strip_prefix("xml") else {
        return false;
    };
    let Some(("1.0", mut rest)) = declaration_field(rest, "version") else {
        return false;
    };
    if rest.trim_start_matches(xml_space).starts_with("encoding") {
        let Some((value, next)) = declaration_field(rest, "encoding") else {
            return false;
        };
        if !crate::go_text::go_equal_fold(value, "UTF-8") || !value.is_ascii() {
            return false;
        }
        rest = next;
    }
    if rest.trim_start_matches(xml_space).starts_with("standalone") {
        let Some(("yes" | "no", next)) = declaration_field(rest, "standalone") else {
            return false;
        };
        rest = next;
    }
    rest.trim_start_matches(xml_space).is_empty()
}

fn declaration_field<'a>(input: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    if !input.starts_with(xml_space) {
        return None;
    }
    let field = input.trim_start_matches(xml_space).strip_prefix(name)?;
    let value = field
        .trim_start_matches(xml_space)
        .strip_prefix('=')?
        .trim_start_matches(xml_space);
    let quote = value.chars().next().filter(|ch| matches!(ch, '\'' | '"'))?;
    value.strip_prefix(quote)?.split_once(quote)
}
