use std::{future::Future, pin::Pin};

use serde_json::value::RawValue;

use super::{Request, check_response};
use crate::config::session::Session;
use crate::endpoint::Base;
use crate::model::wire::go_json;
use crate::wire::product::{
    evidence::Evidence,
    guard::SourceSet,
    operation::{self, Operation, Output, Reflection, RouteAuth},
    options::Options,
    sender::{self, BearerSource, BearerToken},
};
use crate::wire::strict_json::{Shape, ShapeField, validate_canonical_shape};
use crate::{ApiError, Error, ErrorClass, RequestContext, Secret, error::SafeText};
use http::{Method, StatusCode};

struct ScopedBearer<'a> {
    source: &'a dyn BearerSource,
    identifiers: &'a [&'a str],
    operation: &'static str,
}

impl BearerSource for ScopedBearer<'_> {
    fn refreshable(&self) -> bool {
        self.source.refreshable()
    }

    fn token<'a>(
        &'a self,
        ctx: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<BearerToken, Error>> + Send + 'a>> {
        Box::pin(async move {
            let token = self.source.token(ctx).await?;
            let mut evidence = Evidence::new();
            if let Some(credentials) = token.signin_credentials.as_deref() {
                evidence
                    .absorb_manifest(credentials)
                    .map_err(|error| *error)?;
            }
            evidence.add_secret(&token.token.access_token);
            if self.identifiers.iter().any(|id| evidence.id_reflects(id)) {
                return Err(evidence.screen_error(credential_conflict(self.operation)));
            }
            Ok(token)
        })
    }

    fn rejected<'a>(
        &'a self,
        ctx: &'a RequestContext,
        sent: &'a Secret,
        evict: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        self.source.rejected(ctx, sent, evict)
    }
}

pub(crate) fn is_log_price(operation: &str) -> bool {
    matches!(operation, LOG_QUOTE | "monitor.CreateLogProject")
}

pub(crate) const LOG_QUOTE: &str = "monitor.QuoteCreateLogProject";

#[derive(Default, serde::Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
pub(crate) struct MonitorDocument {
    #[serde(skip_deserializing)]
    #[cfg_attr(any(test, feature = "test-support"), serde(skip_serializing))]
    raw: Option<Box<RawValue>>,
    #[cfg(any(test, feature = "test-support"))]
    #[serde(skip_deserializing)]
    price: f64,
}

impl Output for MonitorDocument {
    const SCHEMA: Shape<'static> = Shape::Object(&[ShapeField {
        name: "optimumPrice",
        shape: Shape::Any,
    }]);

    fn decode_response(op: &Operation, response: &sender::Response) -> Result<Self, Box<Error>> {
        check_response(op, response)?;
        response.decode_projection(|body| {
            document(op, response.status, body).map(|(raw, _price)| Self {
                raw: Some(raw),
                #[cfg(any(test, feature = "test-support"))]
                price: _price,
            })
        })
    }
}

fn document(
    op: &Operation,
    status: StatusCode,
    body: &[u8],
) -> Result<(Box<RawValue>, f64), Box<Error>> {
    if is_log_price(op.id) {
        return log_document(op, status, body);
    }
    if body.is_empty() {
        return Err(Box::new(invalid(op.id)));
    }
    let text = go_json(body);
    let raw: Box<RawValue> = serde_json::from_str(&text).map_err(|_| {
        Box::new(error(
            op.id,
            Some(200),
            "InvalidResponse",
            "quota response withheld",
            false,
        ))
    })?;
    validate_canonical_shape(
        raw.get().as_bytes(),
        &MonitorDocument::SCHEMA,
        raw.get().len(),
    )
    .map_err(|_| Box::new(invalid(op.id)))?;
    let quoted = price(&raw).ok_or_else(|| Box::new(invalid(op.id)))?;
    Ok((raw, quoted))
}

pub(crate) fn price(raw: &RawValue) -> Option<f64> {
    #[derive(serde::Deserialize)]
    struct Price<'a> {
        #[serde(rename = "optimumPrice", borrow)]
        value: &'a RawValue,
    }
    let wire: Price<'_> = serde_json::from_str(raw.get()).ok()?;
    let text = wire.value.get();
    if !matches!(text.as_bytes().first(), Some(b'-' | b'0'..=b'9')) {
        return None;
    }
    let price = text.parse::<f64>().ok()?;
    let mantissa = text.split(['e', 'E']).next()?;
    (price.is_finite()
        && price >= 0.0
        && (price != 0.0 || mantissa.trim_matches(['-', '.', '0']).is_empty()))
    .then_some(price)
}

pub(super) async fn exchange(
    runtime: sender::Runtime<'_>,
    base: &Base,
    operation: &Operation,
    req: Request<'_>,
    body: bytes::Bytes,
    evidence: &mut Evidence,
    auth: (&dyn BearerSource, &[&str], &SourceSet),
) -> Result<Box<RawValue>, Box<Error>> {
    let (source, identifiers, sources) = auth;
    if let Some(configured) = runtime.configured_credentials {
        evidence.absorb(configured);
    }
    if identifiers.iter().any(|id| evidence.id_reflects(id)) {
        return Err(Box::new(
            evidence.screen_error(credential_conflict(operation.id)),
        ));
    }
    let source = ScopedBearer {
        source,
        identifiers,
        operation: operation.id,
    };
    let result = operation::execute_with_evidence::<MonitorDocument>(
        runtime,
        base,
        operation,
        &Options::with_sources(sources),
        req.path,
        req.query,
        &source,
        body,
        evidence,
    )
    .await;
    match result {
        Ok((_, output)) => output.raw.ok_or_else(|| Box::new(invalid(operation.id))),
        Err(failure) => Err(Box::new(failure_error(
            operation.id,
            failure.into_parts().0,
            evidence,
        ))),
    }
}

pub(crate) async fn exchange_order_price(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    req: Request<'_>,
    (sources, listed, cap): (&SourceSet, f64, f64),
) -> Result<(Box<RawValue>, SourceSet), Box<Error>> {
    let super::Product::Monitor {
        identifiers,
        no_redirect,
    } = req.product
    else {
        return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
    };
    let base = req
        .product
        .endpoint(session)
        .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
    let operation = Operation {
        id: req.operation,
        template: req.template,
        method: Method::POST,
        class: crate::wire::product::redirect::Classification::Read,
        retry: crate::wire::product::redirect::Retry::Repeatable,
        success: &[StatusCode::OK],
        cap: if is_log_price(req.operation) {
            8 << 20
        } else {
            1 << 20
        },
        allow_recovery: true,
        allow_empty: false,
        no_output: false,
        keep_status: false,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: false,
        reflection: Reflection::Guard,
        no_redirect,
        report_redirect: no_redirect,
        retry_config: crate::wire::product::retry::Config::default(),
    };
    let body = req
        .body
        .map(crate::model::sorted_value::to_vec)
        .transpose()
        .map_err(|_| Box::new(Error::new(ErrorClass::InvalidInput)))?
        .map_or_else(bytes::Bytes::new, bytes::Bytes::from);
    let mut jitter = || session.retry_jitter();
    let runtime = session.runtime(ctx, &mut jitter)?;
    if let Some(configured) = runtime.configured_credentials {
        evidence.absorb(configured);
    }
    if identifiers.iter().any(|id| evidence.id_reflects(id)) {
        return Err(Box::new(
            evidence.screen_error(credential_conflict(operation.id)),
        ));
    }
    let source = ScopedBearer {
        source: session.bearer_source(),
        identifiers,
        operation: operation.id,
    };
    let response = operation::execute_raw(
        runtime,
        base,
        &operation,
        &Options::with_sources(sources),
        req.path,
        req.query,
        RouteAuth::Bearer(&source),
        body,
        evidence,
    )
    .await
    .map_err(|failure| {
        Box::new(failure_error(
            operation.id,
            failure.into_parts().0,
            evidence,
        ))
    })?;
    check_response(&operation, &response)
        .map_err(|error| Box::new(failure_error(operation.id, *error, evidence)))?;
    let projected = response.decode_source(evidence, |body| {
        let (raw, quoted) = document(&operation, response.status, body)?;
        Ok(OrderPriceDocument {
            raw,
            decision: PriceDecision {
                guard: quoted.max(listed),
                cap,
            },
        })
    })?;
    let (document, proof) = projected.into_checked_parts(evidence)?;
    Ok((document.raw, proof.sources()?.clone()))
}

#[derive(serde::Serialize)]
struct OrderPriceDocument {
    #[serde(skip)]
    raw: Box<RawValue>,
    decision: PriceDecision,
}

crate::error::debug_record!(OrderPriceDocument unit);

impl crate::wire::product::output::PublicOutput for OrderPriceDocument {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.decision, identifier, "decision", "decision")
    }
}

#[derive(serde::Serialize)]
struct PriceDecision {
    guard: f64,
    cap: f64,
}

crate::error::debug_record!(PriceDecision unit);

impl crate::wire::product::output::PublicOutput for PriceDecision {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.guard, identifier, "guard", "guard")
            || scan.field(&self.cap, identifier, "cap", "cap")
            || [self.guard, self.cap].into_iter().any(|value| {
                scan.field(&format!("{value:.0}"), false, "price", "price")
                    || scan.field(
                        &crate::output_number::fixed_two(value),
                        false,
                        "price",
                        "price",
                    )
            })
            || scan.field(
                &format!("{:.0} {:.0}", self.guard, self.cap),
                false,
                "price",
                "price",
            )
    }
}

fn failure_error(op: &'static str, failure: Error, evidence: &Evidence) -> Error {
    let terminal = operation::TerminalGuardRedirect::is_in(&failure);
    let api = failure.api_error();
    let status = api.and_then(ApiError::observed_status);
    let result = if failure.is_body_too_large() && is_log_price(op) {
        Error::bare_body_limit()
    } else if failure.is_body_too_large() {
        error(
            op,
            status,
            "ResponseTooLarge",
            "quota response exceeded size limit",
            false,
        )
        .with_body_too_large()
    } else if is_log_price(op) {
        failure
    } else if operation::is_active_transport_failure(&failure) {
        crate::monitor::response_read_failure(
            failure,
            error(
                op,
                status,
                "InvalidResponse",
                "quota response withheld",
                false,
            ),
        )
    } else if matches!(
        failure.class(),
        ErrorClass::Cancelled | ErrorClass::DeadlineExceeded
    ) {
        failure
    } else if let Some(api) =
        api.filter(|api| api.is_for_operation(op) && api.code() != "InvalidResponse")
    {
        let retryable =
            api.retryable() && status.is_none_or(|status| matches!(status, 429 | 502 | 503 | 504));
        let code = if status.is_some_and(|status| status >= 400) {
            ""
        } else {
            "InvalidResponse"
        };
        error(op, status, code, "quota response withheld", retryable)
    } else {
        failure
    };
    evidence.screen_error(operation::TerminalGuardRedirect::mark(result, terminal))
}

fn invalid(op: &'static str) -> Error {
    error(
        op,
        Some(200),
        "InvalidResponse",
        "quota response had invalid structure",
        false,
    )
}

fn error(
    op: &'static str,
    status: Option<u16>,
    code: &str,
    message: &str,
    retryable: bool,
) -> Error {
    Error::from_api(ApiError::new(
        op,
        status,
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        retryable,
    ))
}

fn credential_conflict(op: &'static str) -> Error {
    error(
        op,
        None,
        "InvalidResponse",
        "quota response had invalid structure",
        false,
    )
}

fn log_document(
    op: &Operation,
    status: http::StatusCode,
    body: &[u8],
) -> Result<(Box<RawValue>, f64), Box<Error>> {
    use crate::model::wire::Field;
    use crate::wire::strict_json::validate_exact_shape;
    use serde::Deserialize;
    const PROPERTIES: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "name",
            shape: Shape::Any,
        },
        ShapeField {
            name: "description",
            shape: Shape::Any,
        },
        ShapeField {
            name: "optimumPrice",
            shape: Shape::Any,
        },
        ShapeField {
            name: "originalPrice",
            shape: Shape::Any,
        },
        ShapeField {
            name: "discountPrice",
            shape: Shape::Any,
        },
        ShapeField {
            name: "discountPercent",
            shape: Shape::Any,
        },
    ]);
    const LOG: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "optimumPrice",
            shape: Shape::Any,
        },
        ShapeField {
            name: "originalPrice",
            shape: Shape::Any,
        },
        ShapeField {
            name: "discountPrice",
            shape: Shape::Any,
        },
        ShapeField {
            name: "discountPercent",
            shape: Shape::Any,
        },
        ShapeField {
            name: "propertiesPrice",
            shape: Shape::Array(&PROPERTIES),
        },
    ]);
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Price {
        #[serde(rename = "optimumPrice")]
        optimum: Option<Field<f64>>,
    }
    let decode_failure = || {
        Box::new(error(
            op.id,
            None,
            "",
            &format!("{}: request failed: response failed to decode", op.id),
            false,
        ))
    };
    let text = go_json(body);
    let raw: Box<RawValue> = serde_json::from_str(&text).map_err(|_| decode_failure())?;
    validate_exact_shape(raw.get().as_bytes(), &LOG, raw.get().len())
        .map_err(|_| decode_failure())?;
    crate::model::wire::decode_lenient(|| {
        serde_json::from_str::<Option<crate::monitor::QuoteCreateLogProjectOutput>>(raw.get())
    })
    .map_err(|_| decode_failure())?;
    let price = serde_json::from_str::<Option<Price>>(raw.get())
        .map_err(|_| decode_failure())?
        .and_then(|shape| shape.optimum)
        .map(|field| field.0);
    match price {
        None => Err(Box::new(error(
            op.id,
            Some(status.as_u16()),
            "",
            "quote response had no price",
            false,
        ))),
        Some(value) if value < 0.0 => Err(Box::new(error(
            op.id,
            Some(status.as_u16()),
            "InvalidResponse",
            "quote response had an invalid create price",
            false,
        ))),
        Some(quoted) => Ok((raw, quoted)),
    }
}
