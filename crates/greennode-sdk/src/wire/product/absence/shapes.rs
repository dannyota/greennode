pub(super) fn message_id_matches(body: &[u8], id: &str) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        message: String,
    }
    if !(65..=256).contains(&body.len()) || id.is_empty() || std::str::from_utf8(body).is_err() {
        return false;
    }
    let Ok(reply) = super::super::lossy::from_slice::<Reply>(body) else {
        return false;
    };
    reply.message.match_indices(id).any(|(start, _)| {
        let end = start + id.len();
        let token =
            |ch: char| crate::go_text::credential_key_byte(ch).is_some() || ch == '-' || ch == '_';
        reply.message[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !token(ch))
            && reply.message[end..]
                .chars()
                .next()
                .is_none_or(|ch| !token(ch))
    })
}

pub(super) fn database_absence_matches(body: &[u8], content_type: &str) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        code: u16,
        message: String,
        errors: Vec<std::collections::BTreeMap<String, Option<String>>>,
    }
    let media = content_type.split(';').next().unwrap_or("").trim();
    if body.is_empty()
        || body.len() > 1024
        || std::str::from_utf8(body).is_err()
        || !crate::go_text::go_equal_fold(media, "application/json")
    {
        return false;
    }
    if super::super::lossy::validate(body, 1024, |text, len| {
        crate::wire::strict_json::validate(text, &[], len)
    })
    .is_err()
    {
        return false;
    }
    let Ok(reply) = super::super::lossy::from_slice::<Reply>(body) else {
        return false;
    };
    let [entry] = reply.errors.as_slice() else {
        return false;
    };
    reply.code == 404
        && reply.message == "not_found"
        && entry.len() == 5
        && entry.get("message").and_then(Option::as_deref) == Some("Resource not found")
        && entry.get("action") == Some(&None)
        && entry.get("request") == Some(&None)
        && ["fieldError", "typeError"].iter().all(|key| {
            entry
                .get(*key)
                .is_some_and(|value| value.as_ref().is_none_or(|text| text.len() <= 128))
        })
}

pub(super) fn glb_absence_matches(body: &[u8], content_type: &str) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        code: String,
        error: String,
    }
    if !valid_glb_content_type(content_type)
        || body.is_empty()
        || body.len() > 4096
        || std::str::from_utf8(body).is_err()
    {
        return false;
    }
    super::super::lossy::from_slice::<Reply>(body).is_ok_and(|reply| {
        let _ = reply.error;
        reply.code == "global_load_balancer_not_found"
    })
}

fn valid_glb_content_type(content_type: &str) -> bool {
    let (media, params) = content_type.split_once(';').unwrap_or((content_type, ""));
    if !media.is_ascii() || !crate::go_text::go_equal_fold(media.trim(), "application/json") {
        return false;
    }
    let bytes = params.as_bytes();
    let token = |b: u8| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            )
    };
    let mut index = 0;
    let mut names = std::collections::BTreeMap::new();
    while index < bytes.len() {
        while bytes.get(index).is_some_and(|b| matches!(b, b' ' | b'\t')) {
            index += 1;
        }
        let start = index;
        while bytes.get(index).is_some_and(|b| token(*b)) {
            index += 1;
        }
        if index == start {
            return false;
        }
        let name = &params[start..index];
        while bytes.get(index).is_some_and(|b| matches!(b, b' ' | b'\t')) {
            index += 1;
        }
        if bytes.get(index) != Some(&b'=') {
            return false;
        }
        index += 1;
        while bytes.get(index).is_some_and(|b| matches!(b, b' ' | b'\t')) {
            index += 1;
        }
        let mut value = Vec::new();
        if bytes.get(index) == Some(&b'"') {
            index += 1;
            loop {
                match bytes.get(index).copied() {
                    Some(b'"') => {
                        index += 1;
                        break;
                    }
                    Some(b'\\') => {
                        let Some(next) = bytes.get(index + 1).copied() else {
                            return false;
                        };
                        if matches!(
                            next,
                            b'(' | b')'
                                | b'<'
                                | b'>'
                                | b'@'
                                | b','
                                | b';'
                                | b':'
                                | b'\\'
                                | b'"'
                                | b'/'
                                | b'['
                                | b']'
                                | b'?'
                                | b'='
                        ) {
                            value.push(next);
                            index += 2;
                        } else {
                            value.push(b'\\');
                            index += 1;
                        }
                    }
                    Some(b) if b.is_ascii() && b != b'\r' && b != b'\n' => {
                        value.push(b);
                        index += 1;
                    }
                    _ => return false,
                }
            }
        } else {
            let start = index;
            while bytes.get(index).is_some_and(|b| token(*b)) {
                index += 1;
            }
            if index == start {
                return false;
            }
            value.extend_from_slice(&bytes[start..index]);
        }
        let name = crate::go_text::go_lower(name);
        if names
            .insert(name, value.clone())
            .is_some_and(|earlier| earlier != value)
        {
            return false;
        }
        while bytes.get(index).is_some_and(|b| matches!(b, b' ' | b'\t')) {
            index += 1;
        }
        if index == bytes.len() {
            break;
        }
        if bytes[index] != b';' {
            return false;
        }
        index += 1;
        if params[index..].trim().is_empty() {
            return true;
        }
    }
    true
}
