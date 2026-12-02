use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

use super::Client;
use super::key_writes::DELETE_KEY;
use super::wire::invalid_input;
use crate::wire::product::{
    evidence::Evidence,
    guard::{AcknowledgedId, SourceSet},
    lossy,
    operation::{
        Operation, Reflection, RefusedGuard, RouteAuth, execute_raw, unsafe_guard_response,
    },
    options::{Options, PathIds, Sources},
    redirect::{Classification, Retry},
    response::{active_budget, sanitize_error_text},
    retry,
};
use crate::wire::strict_json::{Shape, ShapeField, validate_canonical_shape};
use crate::{
    ApiError, Clock, Error, ErrorClass, Failure, RecoveryAdvice, RequestContext, Secret,
    WriteDispatch,
};

const CAP: usize = 8 << 20;
const CREATE_KEY: &str = "storage.CreateS3Key";
const CREATE_PROJECT: &str = "storage.CreateProject";
const DELETE_PROJECT: &str = "storage.DeleteProject";

#[derive(Debug)]
pub(super) struct ProjectWriteRefused;

impl crate::error::DetailValue for ProjectWriteRefused {}

#[derive(Clone)]
pub(super) struct KeyAlreadyGone {
    pub(super) sources: SourceSet,
    pub(super) key: String,
}

pub(super) struct EmptyWrite(pub(super) SourceSet);

impl crate::error::ReceiptDetail for EmptyWrite {}

impl crate::error::ReceiptDetail for KeyAlreadyGone {}

#[derive(Clone, Copy)]
pub(super) struct Change {
    pub(super) op: &'static str,
    pub(super) route: &'static str,
    pub(super) method: &'static Method,
    pub(super) retry: Retry,
    pub(super) success: &'static [StatusCode],
    pub(super) sensitive: bool,
}

pub(super) struct Target<'a> {
    pub(super) region: &'a str,
    pub(super) sources: &'a SourceSet,
    pub(super) path: &'a [&'a str],
    pub(super) query: &'a [(&'a str, &'a str)],
}

impl<'a> Target<'a> {
    pub(super) fn region(region: &'a str, sources: &'a SourceSet) -> Self {
        Self {
            region,
            sources,
            path: &[],
            query: &[],
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Ack {
    #[serde(skip)]
    pub(super) status: Option<u16>,
    #[serde(skip)]
    pub(super) acknowledged: Option<AcknowledgedId>,
    #[serde(skip)]
    pub(super) sources: Option<SourceSet>,
    #[serde(skip)]
    gone: Option<KeyAlreadyGone>,
    #[serde(skip)]
    pub(super) issued: Option<Secret>,
    pub(super) success: Option<bool>,
    pub(super) code: Option<Box<RawValue>>,
    pub(super) error_msg: Option<String>,
    pub(super) data: Option<Box<RawValue>>,
}

const fn member(name: &'static str) -> ShapeField<'static> {
    ShapeField {
        name,
        shape: Shape::Any,
    }
}

const ACK: Shape<'static> = Shape::Object(&[
    member("success"),
    member("code"),
    member("errorMsg"),
    member("data"),
    member("datas"),
    member("isNext"),
]);

#[expect(
    clippy::result_large_err,
    reason = "Write failures retain the error and dispatch state"
)]
impl Change {
    pub(super) fn absence(&self) -> crate::wire::product::absence::AbsenceRoute {
        crate::wire::product::absence::AbsenceRoute::global(
            self.op,
            self.method.as_str(),
            self.route,
        )
    }

    fn operation(self) -> Operation {
        Operation {
            id: self.op,
            template: self.route,
            method: self.method.clone(),
            class: Classification::Write,
            retry: self.retry,
            success: self.success,
            cap: CAP,
            allow_recovery: matches!(self.retry, Retry::Repeatable),
            allow_empty: false,
            no_output: false,
            keep_status: false,
            overflow_overrides_status: false,
            sensitive: self.sensitive,
            raw_body: false,
            reflection: if self.op == CREATE_KEY {
                Reflection::PrivateDelivery(&["data", "secretKey"])
            } else {
                Reflection::Redact
            },
            no_redirect: false,
            report_redirect: matches!(self.retry, Retry::Once),
            retry_config: retry::Config::default(),
        }
    }

    pub(super) async fn send(
        self,
        client: &Client,
        ctx: &RequestContext,
        target: Target<'_>,
        body: Option<&Value>,
        evidence: &mut Evidence,
    ) -> Result<Ack, Failure<()>> {
        let body = body
            .map(crate::model::sorted_value::to_vec)
            .transpose()
            .map_err(|_| not_sent(*invalid_input(self.op)))?
            .map_or_else(Bytes::new, Bytes::from);
        self.send_encoded(client, ctx, target, body, evidence, false)
            .await
    }

    pub(super) async fn send_bucket(
        self,
        client: &Client,
        ctx: &RequestContext,
        target: Target<'_>,
        body: Option<&impl serde::Serialize>,
        evidence: &mut Evidence,
    ) -> Result<Ack, Failure<()>> {
        let mut encoded = Vec::new();
        if let Some(body) = body {
            body.serialize(&mut serde_json::Serializer::with_formatter(
                &mut encoded,
                crate::quote::go_marshal::GoMarshal,
            ))
            .map_err(|_| not_sent(*invalid_input(self.op)))?;
        }
        self.send_encoded(client, ctx, target, Bytes::from(encoded), evidence, true)
            .await
    }

    async fn send_encoded(
        self,
        client: &Client,
        ctx: &RequestContext,
        target: Target<'_>,
        body: Bytes,
        evidence: &mut Evidence,
        bucket: bool,
    ) -> Result<Ack, Failure<()>> {
        let session = &client.session;
        let base = session
            .endpoints()
            .storage
            .as_ref()
            .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        let mut operation = self.operation();
        if bucket {
            operation.allow_recovery = !matches!(self.retry, Retry::Once);
        }
        let headers = [("region", target.region), ("region_id", target.region)];
        let options = Options {
            headers: &headers,
            storage_bucket_segment: bucket.then_some(1),
            identifier_query_keys: &["projectId", "project_id", "iam_account_id", "region_id"],
            identifier_paths: if self.op == CREATE_PROJECT {
                crate::quote::input::STORAGE_IDENTIFIERS
            } else {
                &[]
            },
            sources: Sources::Declared(target.sources),
            ..Options::DEFAULT
        };
        let reply = execute_raw(
            runtime,
            base,
            &operation,
            &options,
            target.path,
            target.query,
            RouteAuth::Bearer(session.bearer_source()),
            body,
            evidence,
        )
        .await?;
        let status = reply.status;
        if !self.success.contains(&status) {
            let proof = reply.clean_receipt();
            if self.project_write()
                && status.is_client_error()
                && let Some(receipt) = proof
                && let Some(ack) =
                    lossy::with_normalized(receipt.body(), |text| decode(text, status.as_u16()))
                && ack.success == Some(false)
                && let Some(code) = ack.code().filter(|code| project_refusal_code(code))
            {
                return Err(sent(project_refusal(
                    self.op,
                    status.as_u16(),
                    &code,
                    evidence,
                )));
            }
            let failure = reply
                .classify(
                    self.op,
                    self.success,
                    (true, self.sensitive, self.retry),
                    false,
                )
                .err()
                .map_or_else(|| Error::new(ErrorClass::Api), |error| *error);
            let failure = if self.op == DELETE_KEY.op
                && failure.detail::<RefusedGuard>().is_none()
                && failure.api_error().is_some_and(|api| api.code() == "114")
            {
                match reply.clean_receipt().zip(target.path.first()) {
                    Some((receipt, key)) => match receipt
                        .guard_source(
                            (),
                            crate::wire::product::guard::ReceiptClass::Ordinary,
                            evidence,
                        )
                        .and_then(|proof| proof.sources().cloned())
                    {
                        Ok(sources) => {
                            #[cfg(any(test, feature = "test-support"))]
                            reply.record_projection(&());
                            failure.with_receipt_detail(KeyAlreadyGone {
                                sources,
                                key: (*key).into(),
                            })
                        }
                        Err(refusal) => refusal.with_cause(failure),
                    },
                    None => failure,
                }
            } else {
                failure
            };
            let failure = if self.sensitive {
                let code = sanitize_error_text(
                    failure.api_error().map_or("", ApiError::code),
                    evidence.credentials(),
                );
                let message = if self.op == CREATE_KEY {
                    "key response withheld"
                } else {
                    "project write response withheld"
                };
                failure
                    .with_api_diagnostic(code, sanitize_error_text(message, evidence.credentials()))
            } else {
                failure
            };
            return Err(sent(evidence.screen_error(failure)));
        }
        let acknowledgement = |evidence: &Evidence| -> Result<SourceSet, Failure<()>> {
            reply
                .decode_source(evidence, |_| Ok(()))
                .and_then(|proof| proof.sources().cloned())
                .map_err(|error| sent(*error))
        };
        if status == StatusCode::NO_CONTENT {
            reply
                .check_discarded_acknowledgement(self.op)
                .map_err(|error| sent(*error))?;
            let sources = if bucket
                && matches!(
                    self.op,
                    "storage.PutBucketEncryption" | "storage.DeleteBucket"
                ) {
                Some(acknowledgement(evidence)?)
            } else {
                None
            };
            return Ok(Ack {
                status: Some(204),
                success: Some(true),
                sources,
                ..Default::default()
            });
        }
        let issued = if self.op == CREATE_KEY {
            reply.private_issuance()
        } else {
            None
        };
        let invalid = || {
            Box::new(api(
                self.op,
                Some(status.as_u16()),
                "EmptyResponse",
                "response body was empty or not a JSON envelope; the change may have happened",
                evidence,
            ))
        };
        let decoded = reply.decode_projection(|body| {
            if body.len() > CAP
                || active_budget()
                    .is_some_and(|budget| !budget.charge(body.len().saturating_mul(4)))
            {
                return Err(invalid());
            }
            lossy::with_normalized(body, |text| {
                let ack = decode(text, status.as_u16()).ok_or_else(invalid)?;
                if self.op == CREATE_KEY && key_has_other_container(text) {
                    return Err(Box::new(unsafe_guard_response(self.op)));
                }
                Ok(ack)
            })
        });
        let decoded = decoded.and_then(|mut ack| {
            let Some(receipt) = reply.clean_receipt() else {
                return Ok(ack);
            };
            if ack.success == Some(true) {
                if let Some(id) = ack.id(self.op) {
                    ack.acknowledged = Some(receipt.bind_id(&id)?);
                } else if matches!(
                    self.op,
                    CREATE_PROJECT
                        | DELETE_PROJECT
                        | "storage.CreateBucket"
                        | "storage.DeleteBucket"
                        | "storage.PutBucketEncryption"
                ) {
                    ack.sources = Some(
                        receipt
                            .guard_source(
                                (),
                                crate::wire::product::guard::ReceiptClass::Ordinary,
                                evidence,
                            )?
                            .sources()?
                            .clone(),
                    );
                }
            } else if self.op == DELETE_KEY.op
                && ack.code().as_deref() == Some("114")
                && let Some(key) = target.path.first()
            {
                let sources = receipt
                    .guard_source(
                        (),
                        crate::wire::product::guard::ReceiptClass::Ordinary,
                        evidence,
                    )?
                    .sources()?
                    .clone();
                ack.gone = Some(KeyAlreadyGone {
                    sources,
                    key: (*key).into(),
                });
            }
            Ok(ack)
        });
        if let Some(secret) = issued.as_ref()
            && !evidence.add_issued_with_trimmed(secret)
        {
            return Err(sent(Error::new(ErrorClass::InvalidInput)));
        }
        let mut ack = match decoded {
            Ok(ack) => ack,
            Err(error) if self.op == CREATE_KEY => {
                return Err(match issued {
                    Some(secret) => {
                        let error = if error.has_identity(ErrorClass::NotSettled) {
                            *error
                        } else {
                            Error::new(ErrorClass::NotSettled).with_cause(*error)
                        };
                        sent(error).with_private_delivery(secret)
                    }
                    None => sent(*error),
                });
            }
            Err(error) => {
                if bucket
                    && reply.clean_receipt().is_some()
                    && error
                        .api_error()
                        .is_some_and(|api| api.code() == "EmptyResponse")
                {
                    return Err(sent(
                        (*error).with_receipt_detail(EmptyWrite(acknowledgement(evidence)?)),
                    ));
                }
                return Err(sent(*error));
            }
        };
        ack.issued = issued;
        Ok(ack)
    }

    fn project_write(self) -> bool {
        matches!(self.op, CREATE_PROJECT | DELETE_PROJECT)
    }
}

fn key_has_other_container(text: &str) -> bool {
    serde_json::from_str::<std::collections::BTreeMap<String, &RawValue>>(text).is_ok_and(
        |fields| {
            fields
                .keys()
                .any(|key| crate::wire::strict_json::field_matches("datas", key))
        },
    )
}

fn decode(text: &str, status: u16) -> Option<Ack> {
    validate_canonical_shape(text.as_bytes(), &ACK, text.len()).ok()?;
    let mut ack: Ack = serde_json::from_str(text).ok()?;
    ack.success?;
    ack.status = Some(status);
    Some(ack)
}

fn project_refusal_code(code: &str) -> bool {
    code.parse::<u16>()
        .is_ok_and(|code| matches!(code, 112 | 114 | 400..=499))
}

fn project_refusal(op: &'static str, status: u16, code: &str, evidence: &Evidence) -> Error {
    api(
        op,
        Some(status),
        code,
        "server refused project write; response withheld",
        evidence,
    )
    .with_outer_detail(ProjectWriteRefused)
}

impl Ack {
    fn id(&self, op: &str) -> Option<String> {
        let field = match op {
            CREATE_KEY => "userKeyId",
            CREATE_PROJECT => "projectId",
            _ => return None,
        };
        let raw = self.data.as_deref()?.get();
        let fields: std::collections::BTreeMap<String, &RawValue> =
            serde_json::from_str(raw).ok()?;
        serde_json::from_str::<String>(fields.get(field)?.get())
            .ok()
            .filter(|id| PathIds::Strict.allows(id))
    }

    pub(super) fn confirmation_sources(&self, op: &'static str) -> Result<SourceSet, Box<Error>> {
        self.acknowledged
            .as_ref()
            .map(AcknowledgedId::sources)
            .or_else(|| self.sources.clone())
            .ok_or_else(|| Box::new(unsafe_guard_response(op)))
    }

    pub(super) fn code(&self) -> Option<String> {
        let raw = self.code.as_deref()?.get();
        match raw.as_bytes().first() {
            Some(b'"') => serde_json::from_str(raw).ok(),
            Some(b'-' | b'0'..=b'9') => Some(raw.to_owned()),
            _ => None,
        }
    }

    #[expect(
        clippy::result_large_err,
        reason = "Write failures retain the error and dispatch state"
    )]
    pub(super) fn accepted(
        &self,
        op: &'static str,
        evidence: &Evidence,
        withheld: Option<&str>,
    ) -> Result<(), Failure<()>> {
        if self.success == Some(true) {
            return Ok(());
        }
        let code = self.code().unwrap_or_default();
        if matches!(op, CREATE_PROJECT | DELETE_PROJECT)
            && let Some(status) = self.status
            && project_refusal_code(&code)
        {
            return Err(sent(project_refusal(op, status, &code, evidence)));
        }
        let sanitized = sanitize_error_text(
            self.error_msg.as_deref().unwrap_or_default(),
            evidence.credentials(),
        );
        let text = sanitized.as_str();
        let message = withheld.unwrap_or_else(|| {
            text.get(..text.floor_char_boundary(text.len().min(256)))
                .unwrap_or_default()
        });
        let error = api(op, self.status, &code, message, evidence);
        let error = match &self.gone {
            Some(proof) => error.with_receipt_detail(proof.clone()),
            None => error,
        };
        Err(sent(error))
    }
}

pub(super) fn api(
    op: &'static str,
    status: Option<u16>,
    code: &str,
    message: &str,
    evidence: &Evidence,
) -> Error {
    let safe = |text| sanitize_error_text(text, evidence.credentials());
    let error = evidence.screen_error(Error::from_api(ApiError::without_fallback(
        op,
        status,
        safe(code),
        safe(message),
        false,
    )));
    let class = crate::quote::catalog::storage::storage_refusal_class(code.parse().ok());
    match class {
        Some(class) => Error::new(class).with_cause(error),
        None => error,
    }
}

pub(super) fn field_id(
    op: &'static str,
    field: &str,
    value: &str,
    evidence: &Evidence,
) -> Result<(), Box<Error>> {
    if value.is_empty() || evidence.id_reflects(value) {
        return Err(invalid_input(&format!("{op} requires {field}")));
    }
    if !PathIds::Strict.allows(value) {
        return Err(invalid_input(&format!(
            "{op} requires {field} to match ^[A-Za-z0-9-]+$"
        )));
    }
    Ok(())
}

pub(super) fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}

pub(super) fn sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
}

pub(super) fn join_causes(first: Error, second: Error) -> Error {
    let first = first.with_service_display();
    let second = second.with_service_display();
    let display = format!("{first}\n{second}");
    first
        .with_cause(second)
        .with_joined_service_display(display)
}

pub(super) fn unsettled<T>(
    op: &'static str,
    cause: Error,
    output: Option<T>,
    advice: &str,
    evidence: &Evidence,
) -> Failure<T> {
    let cause = evidence.screen_public_error(cause.with_service_display());
    let detail = cause.to_string();
    let details = detail
        .split('\n')
        .map(|line| sanitize_error_text(line, evidence.credentials()));
    let message = RecoveryAdvice::with_details(
        &format!("{op}: write outcome is unconfirmed"),
        details,
        advice,
        |text| evidence.text_reflects(text),
    );
    Failure::new(
        Error::new(ErrorClass::NotSettled)
            .with_cause(cause)
            .with_outer_detail(message),
        output,
        WriteDispatch::MayHaveBeenSent,
    )
}

pub(super) struct ProjectPoll<'a> {
    caller: &'a RequestContext,
    clock: &'a dyn Clock,
    pub(super) context: RequestContext,
    op: &'static str,
    timeout: &'static str,
}

impl<'a> ProjectPoll<'a> {
    pub(super) fn new(
        caller: &'a RequestContext,
        clock: &'a dyn Clock,
        bound: std::time::Duration,
        op: &'static str,
        timeout: &'static str,
    ) -> Self {
        Self {
            caller,
            clock,
            context: caller.child_with_deadline(clock.monotonic_now() + bound),
            op,
            timeout,
        }
    }

    pub(super) fn result<T>(
        &self,
        evidence: &Evidence,
        step: Result<T, Box<Error>>,
    ) -> Result<T, Box<Error>> {
        if let Some(end) = self.caller.check(self.clock) {
            return Err(step.err().unwrap_or_else(|| Box::new(end.into())));
        }
        if let Some(end) = self.context.check(self.clock) {
            let timeout = super::wire::error(self.op, "", self.timeout, evidence);
            if step
                .as_ref()
                .is_err_and(|error| error.has_identity(ErrorClass::DeadlineExceeded))
            {
                return Err(Box::new(join_causes(*timeout, end.into())));
            }
            return Err(timeout);
        }
        step
    }

    pub(super) async fn pause(&self, evidence: &Evidence) -> Result<(), Box<Error>> {
        const INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
        self.result(evidence, Ok(()))?;
        let _ = self
            .context
            .child_with_deadline(self.clock.monotonic_now() + INTERVAL)
            .wait(self.clock)
            .await;
        self.result(evidence, Ok(()))
    }
}

#[cfg(test)]
mod absence_tests;
#[cfg(test)]
mod retry_tests;
