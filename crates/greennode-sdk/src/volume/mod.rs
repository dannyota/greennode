//! Read vServer volume inventory, snapshots, and prices.

mod attachment;
mod catalog;
mod inventory;
mod model;
mod paid;
mod prices;
mod quotes;
mod retained;
mod snapshots;
#[cfg(test)]
mod tests;
mod wire;
mod write;

pub use attachment::*;
pub use catalog::*;
pub use inventory::*;
pub use model::*;
pub use paid::*;
pub use prices::*;
pub use quotes::*;
pub(crate) use retained::Retained;
pub use snapshots::*;

use std::sync::Arc;

use http::{Method, StatusCode};
use serde::Serialize;
use serde_json::{Value, value::RawValue};

use crate::config::Session;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet},
    operation::{self, Operation, Reflection, RouteAuth},
    options::{Options, PathIds},
    redirect::{Classification, Retry},
    retry, sender,
};
use crate::wire::strict_json::FieldNames;
use crate::{Config, Error, ErrorClass, Failure, RequestContext};
use wire::{CAP, Document, ShapeResult, api, decode, failure, invalid, screen, shape};

type Target<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);

/// Client for vServer volume reads and snapshot inventory.
#[derive(Clone)]
pub struct Client {
    session: Arc<Session>,
    region: String,
    pricing: crate::pricing::Client,
}

#[derive(Clone, Copy)]
struct Read {
    id: &'static str,
    route: &'static str,
    shape_error: &'static str,
    backup: bool,
}

impl Read {
    const fn vserver(id: &'static str, route: &'static str, shape_error: &'static str) -> Self {
        Self {
            id,
            route,
            shape_error,
            backup: false,
        }
    }

    const fn backup(id: &'static str, route: &'static str) -> Self {
        Self {
            id,
            route,
            shape_error: wire::SNAPSHOT_SHAPE,
            backup: true,
        }
    }

    fn operation(self, reflection: Reflection) -> Operation {
        Operation {
            id: self.id,
            template: self.route,
            method: Method::GET,
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: &[StatusCode::OK],
            cap: CAP,
            allow_recovery: true,
            allow_empty: false,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: self.backup,
            reflection,
            no_redirect: false,
            report_redirect: false,
            retry_config: retry::Config::default(),
        }
    }

    fn decode_error(self, issue: wire::ShapeIssue) -> Box<Error> {
        match issue {
            wire::ShapeIssue::Alias => Box::new(operation::unsafe_guard_response(self.id)),
            wire::ShapeIssue::Invalid => shape(self.id, self.shape_error),
        }
    }
}

impl Client {
    /// Shares authentication and connections with the configuration.
    pub fn new(config: &Config) -> Self {
        Self {
            session: Arc::clone(config.session()),
            region: config.region().into(),
            pricing: crate::pricing::Client::new(config),
        }
    }

    async fn project(
        &self,
        ctx: &RequestContext,
        evidence: &mut Evidence,
    ) -> Result<String, Box<Error>> {
        self.session
            .require_project_id_with_evidence(ctx, evidence)
            .await
    }

    fn guard_body(
        &self,
        ctx: &RequestContext,
        evidence: &mut Evidence,
        body: &Value,
    ) -> Result<(), Box<Error>> {
        let mut jitter = || self.session.retry_jitter();
        let runtime = self.session.runtime(ctx, &mut jitter)?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        if evidence.output_reflects(body) {
            return Err(invalid(
                "vngcloud: invalid input: request contains credential material",
            ));
        }
        Ok(())
    }

    fn prepare_read<'a>(
        &'a self,
        ctx: &'a RequestContext,
        read: Read,
        (path, query): Target<'_>,
        evidence: &mut Evidence,
        jitter: &'a mut (dyn FnMut() -> u64 + Send),
    ) -> Result<(sender::Runtime<'a>, &'a crate::endpoint::Base), Box<Error>> {
        let endpoints = self.session.endpoints();
        let base = if read.backup {
            endpoints.vserver_backup.as_ref()
        } else {
            endpoints.vserver.as_ref()
        }
        .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
        let runtime = self.session.runtime(ctx, jitter)?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        if path
            .iter()
            .copied()
            .chain(query.iter().map(|(_, value)| *value))
            .any(|value| evidence.text_reflects(value))
        {
            return Err(invalid(
                "vngcloud: invalid input: request contains credential material",
            ));
        }
        Ok((runtime, base))
    }

    async fn document_projected<T: Serialize>(
        &self,
        ctx: &RequestContext,
        read: Read,
        target: Target<'_>,
        evidence: &mut Evidence,
        options: &Options<'_>,
        from_wire: impl FnOnce(&RawValue, FieldNames) -> ShapeResult<T>,
    ) -> Result<T, Box<Error>> {
        let mut jitter = || self.session.retry_jitter();
        let (runtime, base) = self.prepare_read(ctx, read, target, evidence, &mut jitter)?;
        let operation = read.operation(Reflection::Redact);
        let reply = operation::execute_raw(
            runtime,
            base,
            &operation,
            options,
            target.0,
            target.1,
            RouteAuth::Bearer(self.session.bearer_source()),
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .map_err(|failure| {
            Box::new(
                failure
                    .into_parts()
                    .0
                    .screen_diagnostic_fallback(|text| evidence.text_reflects(text)),
            )
        })?;
        reply
            .classify(
                operation.id,
                operation.success,
                (true, operation.sensitive, operation.retry),
                false,
            )
            .map_err(|error| Box::new(evidence.screen_error(reply.with_absence(*error))))?;
        let names = evidence.field_names();
        reply
            .decode_accepted_projection(|body| {
                let text = crate::model::wire::go_json(body);
                let raw = serde_json::from_str(&text).map_err(|_| {
                    Box::new(evidence.screen_error(api(
                        read.id,
                        None,
                        "",
                        "response failed to decode; body withheld",
                    )))
                })?;
                decode(&Document(Some(raw)), names, from_wire)
                    .map_err(|issue| read.decode_error(issue))
            })
            .map_err(|error| Box::new(reply.with_absence(*error)))
    }

    async fn read_source<T: Serialize + crate::wire::product::output::PublicOutput>(
        &self,
        ctx: &RequestContext,
        read: Read,
        target: Target<'_>,
        evidence: &mut Evidence,
        (sources, receipt_class): (&SourceSet, ReceiptClass),
        from_wire: impl FnOnce(&RawValue, FieldNames) -> ShapeResult<T>,
    ) -> Result<Guarded<T>, Box<Error>> {
        self.read_source_locked(
            ctx,
            read,
            target,
            evidence,
            (sources, receipt_class, None),
            from_wire,
        )
        .await
    }

    async fn read_source_locked<T: Serialize + crate::wire::product::output::PublicOutput>(
        &self,
        ctx: &RequestContext,
        read: Read,
        target: Target<'_>,
        evidence: &mut Evidence,
        (sources, receipt_class, target_lock): (
            &SourceSet,
            ReceiptClass,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
        from_wire: impl FnOnce(&RawValue, FieldNames) -> ShapeResult<T>,
    ) -> Result<Guarded<T>, Box<Error>> {
        let mut jitter = || self.session.retry_jitter();
        let (runtime, base) = self.prepare_read(ctx, read, target, evidence, &mut jitter)?;
        let operation = read.operation(Reflection::Guard);
        let reply = operation::execute_raw(
            runtime,
            base,
            &operation,
            &Options {
                receipt_class,
                target_lock,
                ..Options::with_sources(sources)
            },
            target.0,
            target.1,
            RouteAuth::Bearer(self.session.bearer_source()),
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .map_err(|failure| Box::new(failure.into_parts().0))?;
        reply
            .classify(
                operation.id,
                operation.success,
                (true, operation.sensitive, operation.retry),
                false,
            )
            .map_err(|error| Box::new(evidence.screen_error(*error)))?;
        let receipt = reply
            .clean_receipt()
            .ok_or_else(|| Box::new(operation::unsafe_guard_response(read.id)))?;
        let value = receipt.decode(|body| {
            let text = crate::model::wire::go_json(body);
            let raw = serde_json::from_str(&text).map_err(|_| {
                Box::new(api(
                    read.id,
                    None,
                    "",
                    "response failed to decode; body withheld",
                ))
            })?;
            let value = decode(&Document(Some(raw)), FieldNames::Canonical, from_wire)
                .map_err(|issue| read.decode_error(issue))?;
            #[cfg(any(test, feature = "test-support"))]
            reply.record_projection(&value);
            Ok::<_, Box<Error>>(value)
        })?;
        let guarded = receipt.guard_source(value, receipt_class, evidence)?;
        guarded.recheck(evidence)?;
        Ok(guarded)
    }

    async fn read<T: Serialize + crate::wire::product::output::PublicOutput>(
        &self,
        ctx: &RequestContext,
        read: Read,
        path: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        from_wire: impl FnOnce(&RawValue, FieldNames) -> ShapeResult<T>,
    ) -> Result<T, Box<Error>> {
        let empty = SourceSet::default();
        self.read_output(
            ctx,
            read,
            (path, query),
            evidence,
            &Options::with_sources(&empty),
            from_wire,
        )
        .await
    }

    async fn read_output<T: Serialize + crate::wire::product::output::PublicOutput>(
        &self,
        ctx: &RequestContext,
        read: Read,
        target: Target<'_>,
        evidence: &mut Evidence,
        options: &Options<'_>,
        from_wire: impl FnOnce(&RawValue, FieldNames) -> ShapeResult<T>,
    ) -> Result<T, Box<Error>> {
        let value = self
            .document_projected(ctx, read, target, evidence, options, from_wire)
            .await?;
        screen(evidence, value, read.id)
    }

    async fn read_value<T: Serialize>(
        &self,
        ctx: &RequestContext,
        read: Read,
        path: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        from_wire: impl FnOnce(&RawValue, FieldNames) -> ShapeResult<T>,
    ) -> Result<T, Box<Error>> {
        let empty = SourceSet::default();
        self.document_projected(
            ctx,
            read,
            (path, query),
            evidence,
            &Options::with_sources(&empty),
            from_wire,
        )
        .await
    }
}

fn path_id(op: &str, field: &str, id: &str) -> Result<(), Box<Error>> {
    if !PathIds::Strict.allows(id) {
        return Err(invalid(if id.is_empty() {
            format!("vngcloud: invalid input: {op} requires {field}")
        } else {
            format!("vngcloud: invalid input: {op} requires {field} to match ^[A-Za-z0-9-]+$")
        }));
    }
    Ok(())
}

fn page_query(page: i64, size: i64) -> (String, String) {
    (
        page.max(crate::DEFAULT_PAGE).to_string(),
        if size > 0 {
            size
        } else {
            crate::DEFAULT_PAGE_SIZE
        }
        .to_string(),
    )
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
fn output<T>(result: Result<T, Box<Error>>) -> Result<T, Failure<T>> {
    result.map_err(failure)
}
