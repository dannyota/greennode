use super::{BodyMatcher, SentCredentials, peer};
use crate::wire::product::options::PasswordSlot;

#[cfg(test)]
pub(super) fn body_reflects(
    body: &[u8],
    credentials: &SentCredentials,
    password_slot: Option<PasswordSlot<'_>>,
) -> bool {
    body_reflects_with(
        body,
        credentials,
        password_slot,
        &BodyMatcher::new(credentials, body.len()),
    )
}

pub(in crate::wire::product) fn body_reflects_with(
    body: &[u8],
    credentials: &SentCredentials,
    password_slot: Option<PasswordSlot<'_>>,
    matcher: &BodyMatcher<'_>,
) -> bool {
    if let Some(slot) = password_slot {
        return check_password_body(body, credentials, slot, matcher).unwrap_or(true);
    }
    matcher.reflects(body, false)
        || (!body.is_empty() && peer::retained_request_reflects(matcher, body))
}

fn check_password_body(
    body: &[u8],
    credentials: &SentCredentials,
    slot: PasswordSlot<'_>,
    matcher: &BodyMatcher<'_>,
) -> Option<bool> {
    use serde_json::value::RawValue;
    use std::collections::BTreeMap;
    type Fields<'a> = BTreeMap<String, &'a RawValue>;

    if !matcher.budget().charge(body.len().saturating_mul(3)) {
        return None;
    }
    crate::wire::strict_json::validate(body, &[], body.len()).ok()?;
    let mut fields: Fields<'_> = serde_json::from_slice(body).ok()?;
    let mut user = Fields::new();
    let (authorized_field, password, nested) = match slot {
        PasswordSlot::DatabaseUser(password) => {
            user = serde_json::from_str(fields.remove("user")?.get()).ok()?;
            (user.remove("password")?, password, true)
        }
        PasswordSlot::IamUser(password) => (fields.remove("password")?, password, false),
    };
    let authorized_value =
        zeroize::Zeroizing::new(serde_json::from_str::<String>(authorized_field.get()).ok()?);
    if authorized_value.as_str() != password.expose_secret() {
        return None;
    }
    let reflects = |text: &str| matcher.reflects(text.as_bytes(), false);
    let other_credentials = credentials.without_operation_password(password);
    let authorized = BodyMatcher::shared(&other_credentials, matcher.budget());
    Some(
        (nested && reflects("user"))
            || reflects("password")
            || authorized.reflects(authorized_field.get().as_bytes(), false)
            || fields.into_iter().chain(user).any(|(name, value)| {
                let bytes = value.get().as_bytes();
                reflects(&name)
                    || matcher.reflects(bytes, false)
                    || peer::request_reflects(matcher, bytes, peer::request_identifier_key(&name))
            }),
    )
}
