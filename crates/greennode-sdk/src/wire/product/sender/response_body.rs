use super::Response;
use crate::wire::product::{absence, guard, operation, redirect, response};
use bytes::Bytes;

type Classifier = fn(
    &'static str,
    http::StatusCode,
    Bytes,
    &[http::StatusCode],
    (bool, bool, redirect::Retry),
    &super::SentCredentials,
) -> Result<Bytes, Box<crate::Error>>;

impl Response {
    pub(super) fn from_exchange(
        (reply, work, authenticated): (crate::wire::send::Reply, response::ScanBudget, bool),
        reflection: response::Screen,
        credentials: super::SentCredentials,
        op: &super::Operation<'_>,
        (requested, session_project): (&url::Url, bool),
        answered: &url::Url,
        inputs: super::RouteInputs<'_>,
    ) -> Self {
        use guard::ReceiptPolicy;
        let clean_peer = authenticated
            && op.project_discovery.is_none()
            && !op.catalogue_stream
            && !absence::is_not_found_status(reply.status)
            && reflection.is_clean();
        let (receipt_policy, receipt_screen) = if op.guard.is_some() {
            if matches!(inputs.receipt_policy, ReceiptPolicy::BillingHistory)
                && reply.status == http::StatusCode::OK
            {
                let guard = credentials.guard_credentials();
                let matcher = response::BodyMatcher::shared(&guard, &work);
                (
                    ReceiptPolicy::BillingHistory,
                    reflection.then(|| {
                        super::super::evidence::Evidence::screen_history_with(&matcher, &reply.body)
                    }),
                )
            } else {
                (ReceiptPolicy::Guard, reflection)
            }
        } else if matches!(inputs.receipt_policy, ReceiptPolicy::Transport) {
            let transport = credentials.transport_only();
            (
                ReceiptPolicy::Transport,
                if clean_peer {
                    reflection
                } else {
                    super::super::evidence::Evidence::screen_peer_with(
                        &response::BodyMatcher::shared(&transport, &work),
                        &reply.body,
                        true,
                    )
                },
            )
        } else {
            (inputs.receipt_policy, reflection)
        };
        let terminal_guard_redirect =
            inputs.terminal_redirect(op) && redirect::is_redirect(reply.status);
        let receipt_screen = if terminal_guard_redirect {
            response::Screen::Indeterminate
        } else {
            receipt_screen
        };
        let approval = super::super::exit::current_index().and_then(|index| {
            let generation = index.generation()?;
            Some((index, generation))
        });
        Self {
            status: reply.status,
            headers: reply.headers,
            body: zeroize::Zeroizing::new(reply.body),
            body_cap: op.cap,
            work,
            approval,
            credentials,
            reflection,
            clean_peer,
            terminal_guard_redirect,
            receipt_screen,
            receipt_policy,
            receipt: guard::ReceiptSlot::default(),
            project_output: inputs.project_output
                && (inputs.redact_output || reflection.is_clean()),
            write_response: matches!(op.class, redirect::Classification::Write),
            transport_screen: std::sync::OnceLock::new(),
            #[cfg(any(test, feature = "test-support"))]
            flow: Default::default(),
            request: inputs.descriptor.map(|descriptor| {
                let mode = if absence::is_not_found_status(reply.status) {
                    absence::ClassifiedMode::NotFound
                } else if let Some(project) = op.project_discovery {
                    absence::ClassifiedMode::Stream(project.accepted.contains(&reply.status))
                } else if op.catalogue_stream {
                    absence::ClassifiedMode::Stream(true)
                } else if authenticated {
                    absence::ClassifiedMode::Json
                } else {
                    absence::ClassifiedMode::Opaque
                };
                absence::RequestIdentity::new(
                    descriptor,
                    &op.method,
                    (requested, inputs.path, session_project),
                    answered,
                    mode,
                )
            }),
        }
    }

    pub(crate) fn with_terminal_guard_redirect(&self, error: crate::Error) -> crate::Error {
        operation::TerminalGuardRedirect::mark(error, self.terminal_guard_redirect)
    }

    pub(in crate::wire::product) fn approval_current(&self) -> bool {
        self.approval
            .as_ref()
            .is_some_and(|(index, generation)| index.released(*generation))
    }

    pub(crate) fn clean_receipt(&self) -> Option<guard::CleanReceipt<'_>> {
        if !self.approval_current() || !self.work.charge(0) {
            return None;
        }
        let request = self.request.as_ref()?.direct_identity()?;
        let pool = self.receipt.pool.clone().or_else(|| {
            self.approval
                .as_ref()
                .and_then(|(index, _)| index.receipt_pool())
        });
        Some(
            guard::CleanReceipt::new(
                &self.body,
                self.receipt_screen.clean()?,
                request,
                self.receipt_policy,
            )
            .with_slot(pool, &self.receipt, &self.work),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn discard_flow(&self) {
        if let Some(producer) = self
            .request
            .as_ref()
            .and_then(absence::RequestIdentity::flow_producer)
        {
            producer.discard();
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn record_projection(&self, value: &impl serde::Serialize) {
        super::super::exit::flow::record_projection(self.request.as_ref(), value);
    }

    pub(crate) fn decode_source<T: super::super::output::PublicOutput + serde::Serialize>(
        &self,
        evidence: &super::super::evidence::Evidence,
        decode: impl FnOnce(&[u8]) -> Result<T, Box<crate::Error>>,
    ) -> Result<guard::Guarded<T>, Box<crate::Error>> {
        let result = (|| {
            let receipt = self.clean_receipt().ok_or_else(|| {
                let id = self
                    .request
                    .as_ref()
                    .map_or("", absence::RequestIdentity::operation);
                guard::guard_refusal(id)
            })?;
            let value = response::with_budget(&self.work, || decode(receipt.body()))?;
            #[cfg(any(test, feature = "test-support"))]
            self.record_projection(&value);
            receipt.guard_source(value, self.receipt.class, evidence)
        })();
        #[cfg(any(test, feature = "test-support"))]
        if result.is_err() {
            self.discard_flow();
        }
        result
    }

    pub(crate) fn decode_projection<T>(
        &self,
        decode: impl FnOnce(&[u8]) -> Result<T, Box<crate::Error>>,
    ) -> Result<T, Box<crate::Error>> {
        let result = self.decode_projected_body(decode);
        #[cfg(any(test, feature = "test-support"))]
        if result.is_err() {
            self.discard_flow();
        }
        result
    }

    pub(crate) fn decode_deferred<T>(
        &self,
        decode: impl FnOnce(&[u8]) -> Result<T, Box<crate::Error>>,
    ) -> Result<T, Box<crate::Error>> {
        let result = self.decode_projected_body(decode);
        #[cfg(any(test, feature = "test-support"))]
        if result.is_err() {
            self.discard_flow();
        }
        result
    }

    pub(crate) fn finish_deferred<T: operation::FlowOutput, E>(&self, result: &Result<T, E>) {
        #[cfg(any(test, feature = "test-support"))]
        match result {
            Ok(value) => self.record_projection(value),
            Err(_) => self.discard_flow(),
        }
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = result;
    }

    pub(crate) fn decode_accepted_projection<T: operation::FlowOutput>(
        &self,
        decode: impl FnOnce(&[u8]) -> Result<T, Box<crate::Error>>,
    ) -> Result<T, Box<crate::Error>> {
        self.decode_projection(|body| {
            let value = decode(body)?;
            #[cfg(any(test, feature = "test-support"))]
            self.record_projection(&value);
            Ok(value)
        })
    }

    pub(in crate::wire::product) fn decode_typed_projection<T: operation::Output>(
        &self,
        decode: impl FnOnce(&[u8]) -> Result<T, Box<crate::Error>>,
    ) -> Result<T, Box<crate::Error>> {
        self.decode_projection(|body| {
            let value = decode(body)?;
            #[cfg(any(test, feature = "test-support"))]
            if !self.flow.typed {
                self.record_projection(&value);
            }
            Ok(value)
        })
    }

    fn decode_projected_body<T>(
        &self,
        decode: impl FnOnce(&[u8]) -> Result<T, Box<crate::Error>>,
    ) -> Result<T, Box<crate::Error>> {
        if self.project_output && self.approval_current() && self.work.charge(0) {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(producer) = &self.flow.producer {
                producer.expose_body();
            }
            return response::with_budget(&self.work, || decode(&self.body));
        }
        let receipt = self.clean_receipt().ok_or_else(|| {
            let id = self
                .request
                .as_ref()
                .map_or("", absence::RequestIdentity::operation);
            let refusal = operation::unsafe_guard_response(id);
            Box::new(if self.write_response && self.status.is_success() {
                crate::Error::new(crate::ErrorClass::NotSettled).with_cause(refusal)
            } else {
                refusal
            })
        })?;
        response::with_budget(&self.work, || decode(receipt.body()))
    }

    pub(crate) fn decode_monitor_write<T: operation::FlowOutput>(
        &self,
        decode: impl FnOnce(&[u8]) -> Result<T, Box<crate::Error>>,
    ) -> Result<T, Box<crate::Error>> {
        let operation = self
            .request
            .as_ref()
            .map_or("", absence::RequestIdentity::operation);
        let receipt = self.clean_receipt().filter(|_| {
            self.write_response
                && operation.starts_with("monitor.")
                && matches!(self.receipt_policy, guard::ReceiptPolicy::Transport)
        });
        let receipt = receipt.ok_or_else(|| self.unconfirmed_acknowledgement(operation))?;
        if !self.work.charge(self.body.len().saturating_mul(4)) {
            return Err(self.unconfirmed_acknowledgement(operation));
        }
        let result = response::with_budget(&self.work, || decode(receipt.body()));
        #[cfg(any(test, feature = "test-support"))]
        if !self.flow.typed {
            if let Ok(value) = &result {
                self.record_projection(value);
            } else {
                self.discard_flow();
            }
        }
        result
    }

    pub(crate) fn private_issuance(&self) -> Option<crate::Secret> {
        let guard::ReceiptPolicy::PrivateIssuance(path) = self.receipt_policy else {
            return None;
        };
        let passes = 4_usize.saturating_add(path.len().saturating_mul(2));
        if !self.approval_current()
            || !self.status.is_success()
            || self.body.len() > self.body_cap
            || !self.work.charge(self.body.len().saturating_mul(passes))
        {
            return None;
        }
        self.request.as_ref()?.direct()?;
        let text = crate::model::wire::go_json(&self.body);
        let secret = private_field(&text, path)?;
        if secret.expose_secret().is_empty()
            || response::BodyMatcher::shared(&self.credentials.wire_credentials(), &self.work)
                .reflects(secret.expose_secret().as_bytes(), false)
        {
            return None;
        }
        Some(secret)
    }

    pub(crate) fn malformed_json(&self) -> bool {
        serde_json::from_str::<&serde_json::value::RawValue>(&crate::model::wire::go_json(
            &self.body,
        ))
        .is_err()
    }

    pub(crate) fn empty_body(&self) -> bool {
        self.body.is_empty()
    }

    pub(crate) fn classify(
        &self,
        operation: &'static str,
        success: &[http::StatusCode],
        rules: (bool, bool, redirect::Retry),
        full: bool,
    ) -> Result<(), Box<crate::Error>> {
        let classify = if full {
            response::classify_full
        } else {
            response::classify
        };
        self.classify_body(operation, success, rules, &self.body, classify)
    }

    pub(crate) fn classify_with_source(
        &self,
        operation: &'static str,
        success: &[http::StatusCode],
        rules: (bool, bool, redirect::Retry),
        allowed_server_errors: &[http::StatusCode],
        evidence: &super::super::evidence::Evidence,
    ) -> Result<(), Box<crate::Error>> {
        self.classify(operation, success, rules, false)
            .map_err(|mut error| {
                match self.classified_source(operation, allowed_server_errors, evidence) {
                    Some(Ok(source)) => {
                        error.remove_absence();
                        Box::new(error.with_classified_source(source))
                    }
                    Some(Err(refusal)) => {
                        error.remove_absence();
                        Box::new(refusal.with_cause(*error))
                    }
                    None => {
                        error.remove_absence();
                        error
                    }
                }
            })
    }

    fn classified_source(
        &self,
        operation: &'static str,
        allowed_server_errors: &[http::StatusCode],
        evidence: &super::super::evidence::Evidence,
    ) -> Option<Result<absence::ClassifiedSource, Box<crate::Error>>> {
        self.capture_classified(
            Some(operation),
            allowed_server_errors,
            evidence.receipt_pool(),
        )
    }

    pub(in crate::wire::product) fn not_found_source(
        &self,
    ) -> Option<Result<absence::ClassifiedSource, Box<crate::Error>>> {
        let pool = self.receipt.pool.clone().or_else(|| {
            self.approval
                .as_ref()
                .and_then(|(index, _)| index.receipt_pool())
        });
        self.capture_classified(None, &[], pool)
    }

    fn capture_classified(
        &self,
        operation: Option<&'static str>,
        allowed_server_errors: &[http::StatusCode],
        pool: Option<crate::wire::product::exit::ReceiptPool>,
    ) -> Option<Result<absence::ClassifiedSource, Box<crate::Error>>> {
        if self.body.len() > self.body_cap
            || !(absence::is_not_found_status(self.status)
                || self.status.is_server_error() && allowed_server_errors.contains(&self.status))
        {
            return None;
        }
        self.clean_request()?;
        let request =
            self.request.as_ref()?.direct_identity().filter(|request| {
                operation.is_none_or(|operation| request.operation() == operation)
            })?;
        let policy = if matches!(self.receipt_policy, guard::ReceiptPolicy::Guard) {
            guard::ReceiptPolicy::Guard
        } else {
            guard::ReceiptPolicy::All
        };
        let body = guard::CleanReceipt::new(
            &self.body,
            self.reflection.clean()?,
            request.clone(),
            policy,
        )
        .with_slot(pool, &self.receipt, &self.work);
        Some(body.classified().map(|proof| {
            absence::ClassifiedSource::new(
                request,
                self.status,
                proof,
                &self.body,
                self.headers
                    .get(http::header::CONTENT_TYPE)
                    .map_or("", |value| value.to_str().unwrap_or("\u{fffd}")),
            )
        }))
    }

    pub(crate) fn classify_normalized_json(
        &self,
        operation: &'static str,
        success: &[http::StatusCode],
        rules: (bool, bool, redirect::Retry),
    ) -> Result<(), Box<crate::Error>> {
        let body = crate::model::wire::go_json(&self.body);
        self.classify_body(
            operation,
            success,
            rules,
            body.as_bytes(),
            response::classify,
        )
    }

    pub(crate) fn classify_strict_json(
        &self,
        operation: &'static str,
        success: &[http::StatusCode],
        rules: (bool, bool, redirect::Retry),
        fields: &[crate::wire::strict_json::Field<'_>],
    ) -> Result<(), Box<crate::Error>> {
        if success.contains(&self.status) {
            return Ok(());
        }
        let body = if self.work.charge(self.body.len().saturating_mul(2)) {
            crate::wire::product::lossy::with_normalized(&self.body, |text| {
                crate::wire::strict_json::validate(text.as_bytes(), fields, text.len())
                    .map(|()| Bytes::copy_from_slice(text.as_bytes()))
                    .unwrap_or_default()
            })
        } else {
            Bytes::new()
        };
        self.classify_body(operation, success, rules, &body, response::classify)
    }

    pub(crate) fn classify_billing_transport(
        &self,
        operation: &'static str,
        rules: (bool, bool, redirect::Retry),
    ) -> Result<(), Box<crate::Error>> {
        let body = if self.body.trim_ascii().starts_with(b"[")
            && !response::has_transport_error_entries(&self.body)
        {
            &[]
        } else {
            self.body.as_slice()
        };
        self.classify_body(operation, &[], rules, body, response::classify)
    }

    pub(crate) fn billing_envelope_refusal(
        &self,
        operation: &'static str,
    ) -> Option<Box<crate::Error>> {
        use crate::wire::strict_json::{Shape, ShapeField, validate_folded_canonical_shape};
        const FIELDS: Shape<'static> = Shape::Object(&[
            ShapeField {
                name: "code",
                shape: Shape::Any,
            },
            ShapeField {
                name: "message",
                shape: Shape::Any,
            },
            ShapeField {
                name: "data",
                shape: Shape::Any,
            },
        ]);
        if self.body.len() > self.body_cap || !self.work.charge(self.body.len().saturating_mul(4)) {
            return None;
        }
        let text = crate::model::wire::go_json(&self.body);
        validate_folded_canonical_shape(text.as_bytes(), &FIELDS, text.len()).ok()?;
        let (code, message) = response::billing_envelope_fields(&text)?;
        let code = response::with_budget(&self.work, || {
            response::sanitize_error_text(&code, &self.credentials)
        });
        if code.as_str().is_empty() {
            return None;
        }
        let message = response::with_budget(&self.work, || {
            response::sanitize_billing_refusal_message(message, &self.credentials)
        });
        Some(Box::new(crate::Error::from_api(
            crate::ApiError::without_fallback(
                operation,
                Some(self.status.as_u16()),
                code,
                message,
                false,
            ),
        )))
    }

    fn classify_body(
        &self,
        operation: &'static str,
        success: &[http::StatusCode],
        rules: (bool, bool, redirect::Retry),
        body: &[u8],
        classify: Classifier,
    ) -> Result<(), Box<crate::Error>> {
        if success.contains(&self.status) {
            return Ok(());
        }
        response::with_budget(&self.work, || {
            classify(
                operation,
                self.status,
                Bytes::copy_from_slice(body),
                success,
                rules,
                &self.credentials,
            )
        })
        .map(drop)
        .map_err(|error| Box::new(self.with_absence(*error)))
    }

    fn transport_screen(&self) -> response::Screen {
        if !self.approval_current() || !self.work.charge(0) {
            return response::Screen::Indeterminate;
        }
        if self.clean_peer {
            return response::Screen::Clean;
        }
        *self.transport_screen.get_or_init(|| {
            let credentials = self.credentials.wire_credentials();
            super::super::evidence::Evidence::screen_peer_with(
                &response::BodyMatcher::shared(&credentials, &self.work),
                &self.body,
                true,
            )
        })
    }

    pub(in crate::wire::product) fn check_write_acknowledgement(
        &self,
        operation: &operation::Operation,
    ) -> Result<(), Box<crate::Error>> {
        if self.write_response && operation.no_output && operation.success.contains(&self.status) {
            self.check_discarded_acknowledgement(operation.id)?;
        }
        Ok(())
    }

    pub(crate) fn check_discarded_acknowledgement(
        &self,
        operation: &'static str,
    ) -> Result<(), Box<crate::Error>> {
        if self.transport_screen().is_clean() {
            Ok(())
        } else {
            Err(self.unconfirmed_acknowledgement(operation))
        }
    }

    pub(crate) fn check_opaque_acknowledgement(
        &self,
        operation: &'static str,
    ) -> Result<(), Box<crate::Error>> {
        (self.approval_current()
            && self.work.charge(0)
            && response::BodyMatcher::shared(&self.credentials.wire_credentials(), &self.work)
                .scan(&self.body, false)
                .is_clean())
        .then_some(())
        .ok_or_else(|| self.unconfirmed_acknowledgement(operation))
    }

    fn unconfirmed_acknowledgement(&self, operation: &'static str) -> Box<crate::Error> {
        Box::new(
            crate::Error::new(crate::ErrorClass::NotSettled)
                .with_cause(operation::unsafe_guard_response(operation)),
        )
    }

    pub(crate) fn database_rejected_fields(&self) -> Vec<&'static str> {
        use serde::Deserialize;
        #[derive(Deserialize)]
        struct Entry {
            field: String,
        }
        #[derive(Deserialize)]
        struct Fields {
            #[serde(rename = "fieldError")]
            entries: Vec<Entry>,
        }
        let Ok(fields) = crate::wire::product::lossy::from_slice::<Fields>(&self.body) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for entry in fields.entries.iter().take(20) {
            let field = crate::go_text::go_lower(
                &FIELD_INDEX
                    .as_ref()
                    .map_or(std::borrow::Cow::Borrowed(entry.field.as_str()), |index| {
                        index.replace_all(&entry.field, "")
                    }),
            );
            let name = match field.as_str() {
                "name" => "Name",
                "password" | "user.password" => "Password",
                "user.name" | "username" => "Username",
                "databases.name" | "user.databases.name" | "databasename" => "DatabaseName",
                "volumetype" => "StorageTypeID",
                "volumesize" => "StorageSize",
                "packageid" => "FlavorID",
                "locatezoneid" => "ZoneID",
                "netids" => "SubnetID",
                _ => continue,
            };
            if !names.contains(&name) {
                names.push(name);
            }
            if names.len() == 5 {
                break;
            }
        }
        names
    }
}

fn private_field(body: &str, path: &[&str]) -> Option<crate::Secret> {
    use crate::wire::strict_json::{field_matches, validate};
    use serde_json::value::RawValue;
    use std::collections::BTreeMap;

    if path.is_empty() {
        return None;
    }
    validate(body.as_bytes(), &[], body.len()).ok()?;
    let mut selected = body;
    for key in path {
        let values: BTreeMap<String, &RawValue> = serde_json::from_str(selected).ok()?;
        if values
            .keys()
            .any(|name| name != key && field_matches(key, name))
        {
            return None;
        }
        selected = values.get(*key)?.get();
    }
    serde_json::from_str::<String>(selected)
        .ok()
        .map(crate::Secret::new)
}

static FIELD_INDEX: std::sync::LazyLock<Option<regex_lite::Regex>> =
    std::sync::LazyLock::new(|| regex_lite::Regex::new(r"\[[0-9]*\]").ok());

#[cfg(test)]
mod tests {
    use super::private_field;

    #[test]
    fn private_issuance_requires_the_declared_object_path() {
        let path = &["data", "secretKey"];
        let clean = r#"{"data":{"secretKey":"toy-issued-value"}}"#;
        assert!(private_field(clean, path).is_some());
        assert!(private_field(r#"{"secretKey":"toy-issued-value"}"#, &["secretKey"]).is_some());
        for body in [
            r#"{"other":{"secretKey":"toy-issued-value"}}"#,
            r#"{"data":[{"secretKey":"toy-issued-value"}]}"#,
            r#"{"data":{"secretKey":123}}"#,
            r#"{"data":{},"data":{"secretKey":"toy-issued-value"}}"#,
            r#"{"Data":{},"data":{"secretKey":"toy-issued-value"}}"#,
            r#"{"data":{"SecretKey":"other","secretKey":"toy-issued-value"}}"#,
        ] {
            assert!(private_field(body, path).is_none());
        }
    }
}
