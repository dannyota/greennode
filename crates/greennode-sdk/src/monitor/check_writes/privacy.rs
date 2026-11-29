use super::{Check, CheckRequest, Mutation, check_ids};
use crate::monitor::privacy::{
    Authorization, CollectionError, JsonValue, check_budget, collect_json, collect_received,
    collect_url,
};
use crate::wire::product::evidence::Evidence;
use crate::{Error, Failure, Secret};
use serde_json::Value;

#[derive(Default)]
pub(super) struct Privacy {
    diagnostics: Evidence,
    operands: Evidence,
    collection_error: Option<CollectionError>,
}
impl Privacy {
    pub(super) fn from_request(request: &CheckRequest) -> Self {
        let mut value = Self::default();
        value.collection_error = value.collect(request, false).err();
        value
    }
    pub(super) fn admit_response(
        &mut self,
        request: &CheckRequest,
        operation: &'static str,
        evidence: &Evidence,
    ) -> Result<(), Error> {
        collect_received(|| self.collect(request, true))
            .map_err(|error| error.into_error(operation, evidence))
    }

    fn collect(&mut self, request: &CheckRequest, received: bool) -> Result<(), CollectionError> {
        add(&mut self.diagnostics, &request.url, true, received)?;
        add(&mut self.operands, &request.url, false, received)?;
        for (key, value) in request.headers.iter().chain(&request.query).flatten() {
            add(&mut self.diagnostics, value, true, received)?;
            add(&mut self.operands, value, is_credential_key(key), received)?;
        }
        add(&mut self.diagnostics, &request.body, true, received)?;
        add(&mut self.operands, &request.body, false, received)?;
        collect_json(&request.body, is_credential_key, |value, sensitive| {
            match value {
                JsonValue::Text(text) => {
                    add(&mut self.diagnostics, text, true, received)?;
                    add(&mut self.operands, text, sensitive, received)?;
                }
                JsonValue::Number(text) => {
                    let value = Secret::new(text);
                    self.diagnostics.add_diagnostic_redaction(&value, received);
                    if sensitive {
                        self.operands.add_diagnostic_redaction(&value, received);
                    }
                }
            }
            check_budget()
        })
    }
    pub(super) fn check_limit(
        &self,
        operation: &'static str,
        evidence: &Evidence,
    ) -> Result<(), Error> {
        if let Some(error) = self.collection_error {
            return Err(error.into_error(operation, evidence));
        }
        Ok(())
    }
    pub(super) fn diagnostics(&self) -> &Evidence {
        &self.diagnostics
    }
    pub(super) fn validate(
        &self,
        mutation: &Mutation,
        status: u16,
        check: &Check,
        evidence: &Evidence,
    ) -> Result<(), Error> {
        let invalid = || mutation.invalid(status, evidence);
        self.check_limit(mutation.id, evidence)?;
        if check_ids(check).any(|id| evidence.id_reflects(id) || self.operands.id_reflects(id)) {
            return Err(invalid());
        }
        let mut full = serde_json::to_value(check).map_err(|_| invalid())?;
        if reflects(&full, evidence) {
            return Err(invalid());
        }
        if let Some(request) = full
            .get_mut("Config")
            .and_then(|value| value.get_mut("Request"))
            .and_then(Value::as_object_mut)
        {
            request.retain(|key, _| key == "Method");
        }
        if reflects(&full, &self.operands) {
            return Err(invalid());
        }
        Ok(())
    }
    pub(super) fn screen_error(&self, error: Error) -> Error {
        crate::monitor::mutation::screen_details(error, &self.diagnostics)
    }
    pub(super) fn screen_failure<T>(&self, failure: Failure<T>) -> Failure<T> {
        let (error, partial, dispatch) = failure.into_parts();
        Failure::new(self.screen_error(error), partial, dispatch)
    }
    pub(super) fn withheld(&self, text: &str) -> bool {
        self.diagnostics.text_reflects(text)
    }
}
fn add(
    evidence: &mut Evidence,
    value: &str,
    sensitive: bool,
    received: bool,
) -> Result<(), CollectionError> {
    check_budget()?;
    let auth = Authorization::of(value);
    if sensitive || auth.is_some() {
        evidence.add_diagnostic_redaction(&Secret::new(value), received);
    }
    collect_url(evidence, value, received, |key| {
        sensitive || auth.is_some() || is_credential_key(key)
    })?;
    if let Some(auth) = auth {
        evidence.add_diagnostic_redaction(&Secret::new(auth.token()), received);
        auth.collect(evidence, received)?;
    }
    check_budget()
}
fn is_credential_key(key: &str) -> bool {
    let key: String = key
        .chars()
        .filter(|ch| !matches!(ch, '-' | '_'))
        .map(crate::go_text::ascii_lowercase_for_key)
        .collect();
    matches!(
        key.as_str(),
        "authorization"
            | "proxyauthorization"
            | "cookie"
            | "setcookie"
            | "key"
            | "passwd"
            | "pwd"
            | "otp"
            | "otpcode"
            | "otpref"
    ) || [
        "auth",
        "authentication",
        "authkey",
        "password",
        "secret",
        "secretkey",
        "token",
        "apikey",
        "accesskey",
        "privatekey",
        "credential",
        "credentials",
        "signature",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
}
fn reflects(value: &Value, evidence: &Evidence) -> bool {
    use crate::output_number::{Style, f64};
    match value {
        Value::Number(number) => {
            evidence.text_reflects(number.as_str())
                || number.as_f64().is_none_or(|value| {
                    [Style::Json, Style::Fixed].into_iter().any(|style| {
                        f64(value, style).is_none_or(|text| evidence.text_reflects(&text))
                    })
                })
        }
        Value::Object(fields) => fields
            .iter()
            .any(|(key, value)| evidence.text_reflects(key) || reflects(value, evidence)),
        Value::Array(items) => items.iter().any(|item| reflects(item, evidence)),
        _ => evidence.output_reflects(value),
    }
}
