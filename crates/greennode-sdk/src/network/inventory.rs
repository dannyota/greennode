use http::{Method, StatusCode};
use serde_json::{Value, value::RawValue};

use crate::endpoint::Base;
use crate::error::SafeText;
use crate::model::wire::WireField;
use crate::wire::product::{
    absence::AbsenceRoute,
    evidence::{Evidence, SentCredentials},
    guard::{AcknowledgedId, ReceiptClass, SourceSet, decide_with_sources},
    operation::{self, Operation, RouteAuth},
    options::{AttemptCheck, Options, PathIds, Sources},
    output::PublicOutput,
    redirect::{Classification, Retry},
    retry,
    sender::Response,
};
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext};

use super::Client;
use super::mutations::{Destination, Mutation, check_active_wait, not_sent, tick_active_wait};

const CAP: usize = 8 << 20;

#[derive(Clone, Copy)]
pub(super) enum InventoryStyle {
    Plain,
    Region,
    Server,
    ServerGuard,
}

#[derive(Clone, Copy)]
pub(super) struct InventoryRead {
    pub(super) id: &'static str,
    pub(super) template: &'static str,
    pub(super) style: InventoryStyle,
}

pub(super) struct Selection<'a> {
    pub(super) path: &'a [&'a str],
    pub(super) query: &'a [(&'a str, &'a str)],
    pub(super) options: Options<'a>,
}

impl<'a> Selection<'a> {
    pub(super) fn path(path: &'a [&'a str]) -> Self {
        Self {
            path,
            query: &[],
            options: Options::DEFAULT,
        }
    }
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl InventoryRead {
    pub(super) fn check_path(self, field: &str, id: &str) -> Result<(), Error> {
        if PathIds::Strict.allows(id) {
            return Ok(());
        }
        let requirement = if id.is_empty() {
            String::new()
        } else {
            " to match ^[A-Za-z0-9-]+$".into()
        };
        Err(Error::new(ErrorClass::InvalidInput).with_cause(api(
            "",
            "InvalidUsage",
            &format!(
                "vngcloud: invalid input: {} requires {field}{requirement}",
                self.id
            ),
        )))
    }

    pub(super) fn shape(self, evidence: &Evidence) -> Error {
        let error = match self.style {
            InventoryStyle::Plain => self.syntax(),
            InventoryStyle::Region => api(
                self.id,
                "InvalidResponse",
                "invalid or incomplete inventory; body withheld",
            ),
            InventoryStyle::Server | InventoryStyle::ServerGuard => api(
                self.id,
                "InvalidResponse",
                "invalid server response; body withheld",
            ),
        };
        screen(error, evidence)
    }

    pub(super) fn refused(self, evidence: &Evidence) -> Error {
        screen(
            api(
                self.id,
                "InvalidResponse",
                "invalid endpoint response; body withheld",
            ),
            evidence,
        )
    }

    fn syntax(self) -> Error {
        api(self.id, "", "response failed to decode; body withheld")
    }

    pub(super) fn decode<'a, T: serde::Deserialize<'a>>(
        self,
        body: &'a str,
        evidence: &Evidence,
    ) -> Result<T, Error> {
        if serde_json::from_str::<&RawValue>(body).is_err() {
            return Err(screen(self.syntax(), evidence));
        }
        crate::wire::strict_json::validate(body.as_bytes(), &[], body.len())
            .map_err(|_| self.shape(evidence))?;
        serde_json::from_str(body).map_err(|_| self.shape(evidence))
    }

    pub(super) fn retain<T: WireField>(
        self,
        mut output: T,
        evidence: &Evidence,
    ) -> Result<T, Error> {
        if output.redact(evidence) {
            Ok(output)
        } else {
            Err(self.shape(evidence))
        }
    }
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl Client {
    pub(super) async fn mutate_using_sources<O>(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        (ids, body): (&[&str], Option<&Value>),
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<Response, Failure<O>> {
        super::mutations::check_input(mutation.id, evidence, &[], ids, body).map_err(not_sent)?;
        let project = self
            .session
            .require_project_id_with_evidence(ctx, evidence)
            .await
            .map_err(|error| not_sent(screen(*error, evidence)))?;
        let path: Vec<_> = std::iter::once(project.as_str())
            .chain(ids.iter().copied())
            .collect();
        self.mutate(
            ctx,
            mutation,
            Destination {
                base: self.vserver_inventory_base().map_err(not_sent)?,
                path: &path,
                options: Options {
                    sources: Sources::Declared(sources),
                    ..Options::DEFAULT
                },
            },
            body,
            evidence,
        )
        .await
    }

    pub(super) async fn wait_for_active<T>(
        &self,
        ctx: &RequestContext,
        (acknowledged, absence): (&AcknowledgedId, AbsenceRoute),
        latest: &mut T,
        evidence: &mut Evidence,
        mut read: impl for<'a> AsyncFnMut(
            &'a RequestContext,
            &'a str,
            Options<'a>,
            &'a mut Evidence,
        ) -> Result<(T, SourceSet), Error>,
        status: fn(&T) -> &str,
    ) -> Result<(), Error> {
        let clock = self.session.clock();
        let wait =
            ctx.child_with_deadline(clock.monotonic_now() + std::time::Duration::from_secs(60));
        let mut continuation = SourceSet::default();
        let attempt = |credentials: &SentCredentials| {
            acknowledgement_refusal(Some(acknowledged), credentials)
        };
        loop {
            check_active_wait(&wait, ctx, clock)?;
            let id = acknowledged.recheck(evidence).map_err(|error| *error)?;
            let result = read(
                &wait,
                id,
                Options {
                    sources: Sources::Declared(&continuation),
                    attempt_check: Some(AttemptCheck(&attempt)),
                    ..Options::DEFAULT
                },
                evidence,
            )
            .await;
            acknowledged.recheck(evidence).map_err(|error| *error)?;
            continuation = match result {
                Ok((row, proof)) => {
                    let action = decide_with_sources(evidence, &proof, |_| {
                        *latest = row;
                        match status(latest) {
                            "ACTIVE" => check_active_wait(&wait, ctx, clock).map(|()| true),
                            "ERROR" => Err(Error::new(ErrorClass::Failed)),
                            _ => Ok(false),
                        }
                    })
                    .map_err(|error| *error)??;
                    if action {
                        return Ok(());
                    }
                    proof
                }
                Err(error) => {
                    let Some(proof) = error.absence_sources(absence, &[id]) else {
                        return Err(error);
                    };
                    decide_with_sources(evidence, &proof, |_| ()).map_err(|error| *error)?;
                    proof
                }
            };
            tick_active_wait(&wait, ctx, clock).await?;
        }
    }

    pub(super) async fn inventory(
        &self,
        ctx: &RequestContext,
        base: &Base,
        read: InventoryRead,
        selection: Selection<'_>,
        evidence: &mut Evidence,
    ) -> Result<Vec<u8>, Error> {
        self.inventory_response(ctx, base, read, selection, evidence)
            .await?
            .decode_projection(|body| Ok(body.to_vec()))
            .map_err(|error| screen(*error, evidence))
    }

    pub(super) async fn inventory_response(
        &self,
        ctx: &RequestContext,
        base: &Base,
        read: InventoryRead,
        selection: Selection<'_>,
        evidence: &mut Evidence,
    ) -> Result<Response, Error> {
        let protected = !matches!(read.style, InventoryStyle::Plain);
        let guarded_server = matches!(read.style, InventoryStyle::ServerGuard);
        let operation = Operation {
            id: read.id,
            template: read.template,
            method: Method::GET,
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: &[StatusCode::OK],
            cap: CAP,
            allow_recovery: true,
            allow_empty: !protected,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: protected,
            reflection: if guarded_server {
                operation::Reflection::Guard
            } else {
                operation::Reflection::Redact
            },
            no_redirect: protected,
            report_redirect: protected,
            retry_config: retry::Config::default(),
        };
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| *error)?;
        let result = operation::execute_raw(
            runtime,
            base,
            &operation,
            &selection.options,
            selection.path,
            selection.query,
            RouteAuth::Bearer(self.session.bearer_source()),
            bytes::Bytes::new(),
            evidence,
        )
        .await;
        let map_error = |error: Error| {
            if guarded_server
                && let Some(api) = error.api_error()
                && api.observed_status().is_some()
            {
                return super::mutations::with_write_message(
                    read.id,
                    error,
                    "server response withheld",
                    evidence,
                );
            }
            screen(error, evidence)
        };
        let response =
            result.map_err(|error: crate::Failure<()>| map_error(error.into_parts().0))?;
        response
            .classify(
                read.id,
                operation.success,
                (true, protected, operation.retry),
                false,
            )
            .map_err(|error| map_error(*error))?;
        if protected && response.clean_receipt().is_none() {
            return Err(read.shape(evidence));
        }
        Ok(response)
    }
}

fn api(id: &'static str, code: &str, message: &str) -> Error {
    Error::from_api(ApiError::without_fallback(
        id,
        None,
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        false,
    ))
}

pub(super) fn screen(error: Error, evidence: &Evidence) -> Error {
    evidence.screen_error(error)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(super) fn bind_response<T: serde::Serialize + PublicOutput>(
    response: &Response,
    id: &'static str,
    class: ReceiptClass,
    evidence: &Evidence,
    decode: impl FnOnce(&[u8]) -> Result<T, Error>,
) -> Result<(T, SourceSet), Error> {
    let receipt = response
        .clean_receipt()
        .ok_or_else(|| evidence.screen_error(operation::unsafe_guard_response(id)))?;
    let value = receipt.decode(|body| {
        let value = decode(body)?;
        #[cfg(any(test, feature = "test-support"))]
        response.record_projection(&value);
        Ok::<_, Error>(value)
    })?;
    let guarded = receipt
        .guard_source(value, class, evidence)
        .map_err(|error| *error)?;
    let sources = guarded.sources().map_err(|error| *error)?.clone();
    let value = guarded.into_checked(evidence).map_err(|error| *error)?;
    Ok((value, sources))
}

pub(super) fn acknowledgement_refusal(
    id: Option<&AcknowledgedId>,
    credentials: &SentCredentials,
) -> Option<Box<Error>> {
    id?.recheck(&Evidence::from_credentials(credentials)).err()
}

pub(super) fn source_options(sources: &SourceSet) -> Options<'_> {
    Options {
        sources: Sources::Declared(sources),
        ..Options::DEFAULT
    }
}
