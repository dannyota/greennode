pub(crate) mod decode;
pub(crate) mod monitor;

use crate::config::session::Session;
use crate::wire::product::{
    DiscoveryDocument,
    evidence::Evidence,
    guard::SourceSet,
    operation::{self, Operation, Output, RouteAuth},
    options::{AttemptCheck, Options, Pacing},
    redirect::{Classification, Retry},
    retry, sender,
};
use crate::wire::strict_json::{self, Shape};
use crate::{ApiError, Error, ErrorClass, RequestContext, error::SafeText};
use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

#[derive(Clone, Copy)]
pub(crate) enum Product<'a> {
    Monitor {
        identifiers: &'a [&'a str],
        no_redirect: bool,
    },
    Portal,
    Regional,
    Storage(Option<&'a str>),
}

impl<'a> Product<'a> {
    pub(crate) fn endpoint<'s>(self, session: &'s Session) -> Option<&'s crate::endpoint::Base>
    where
        'a: 's,
    {
        let endpoints = session.endpoints();
        match self {
            Self::Monitor { .. } => endpoints.monitor.as_ref(),
            Self::Portal => endpoints.portal.as_ref(),
            Self::Regional => endpoints.vserver.as_ref(),
            Self::Storage(_) => endpoints.storage.as_ref(),
        }
    }
}

pub(crate) struct Request<'a> {
    pub(crate) operation: &'static str,
    pub(crate) template: &'static str,
    pub(crate) product: Product<'a>,
    pub(crate) path: &'a [&'a str],
    pub(crate) query: &'a [(&'a str, &'a str)],
    pub(crate) body: Option<&'a Value>,
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct Document {
    raw: Option<Box<RawValue>>,
    #[serde(skip)]
    raw_len: usize,
}

pub(crate) struct Projection {
    raw: Box<RawValue>,
    #[cfg(any(test, feature = "test-support"))]
    response: Option<Box<sender::Response>>,
}

impl std::fmt::Debug for Projection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Projection")
    }
}

impl Projection {
    pub(crate) fn new(raw: Box<RawValue>, response: Option<sender::Response>) -> Self {
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = response;
        Self {
            raw,
            #[cfg(any(test, feature = "test-support"))]
            response: response.map(Box::new),
        }
    }

    pub(crate) fn decode<T: operation::FlowOutput>(
        self,
        decode: impl FnOnce(&RawValue) -> Result<T, Box<Error>>,
    ) -> Result<T, Box<Error>> {
        let result = decode(&self.raw);
        #[cfg(any(test, feature = "test-support"))]
        if let Some(response) = &self.response {
            response.finish_deferred(&result);
        }
        result
    }
}

impl std::ops::Deref for Projection {
    type Target = RawValue;
    fn deref(&self) -> &Self::Target {
        &self.raw
    }
}

pub(super) enum ExchangeDocument {
    Projection(Projection, usize),
    Source(Box<sender::Response>),
}

impl ExchangeDocument {
    pub(super) fn projection(self) -> Result<(Projection, usize), Box<Error>> {
        match self {
            Self::Projection(raw, length) => Ok((raw, length)),
            Self::Source(_) => Err(Box::new(Error::new(ErrorClass::InvalidInput))),
        }
    }
}

pub(crate) fn api(
    operation: &'static str,
    status: Option<u16>,
    code: &str,
    message: &str,
    retryable: bool,
) -> Error {
    Error::from_api(ApiError::without_fallback(
        operation,
        status,
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        retryable,
    ))
}

pub(crate) fn invalid(operation: &'static str, status: u16) -> Box<Error> {
    Box::new(api(
        operation,
        Some(status),
        "InvalidResponse",
        "invalid discovery response; body withheld",
        false,
    ))
}

impl Output for Document {
    const SCHEMA: Shape<'static> = Shape::Any;
    const RESPONSE_GUARD: Option<sender::ResponseGuard> = Some(guard_discovery);

    fn decode_response(op: &Operation, response: &sender::Response) -> Result<Self, Box<Error>> {
        let status = response.status.as_u16();
        check_response(op, response)?;
        response.decode_projection(|body| {
            let text = crate::model::wire::go_json(body);
            let raw = serde_json::from_str::<Box<RawValue>>(&text).map_err(|_| {
                if op.id == "pricing.GetQuote" {
                    return invalid(op.id, status);
                }
                Box::new(api(
                    op.id,
                    None,
                    "",
                    "response failed to decode; body withheld",
                    false,
                ))
            })?;
            let peer_reflects = !response.reflection.is_clean();
            if body.len() > op.cap
                || strict_json::validate(text.as_bytes(), &[], text.len()).is_err()
                || peer_reflects
            {
                return Err(invalid(op.id, status));
            }
            Ok(Self {
                raw: Some(raw),
                raw_len: body.trim_ascii().len(),
            })
        })
    }
}

fn guard_discovery(
    op: &'static str,
    status: StatusCode,
    _body: &[u8],
    _known: &sender::SentCredentials,
    _sent: &sender::SentCredentials,
    screen: crate::wire::product::response::Screen,
    _budget: &crate::wire::product::response::ScanBudget,
) -> Option<Box<Error>> {
    if op == "pricing.GetQuote" {
        return None;
    }
    (!screen.is_clean()).then(|| invalid(op, status.as_u16()))
}

fn guard_catalogue(
    op: &'static str,
    status: StatusCode,
    body: &[u8],
    known: &sender::SentCredentials,
    sent: &sender::SentCredentials,
    screen: crate::wire::product::response::Screen,
    budget: &crate::wire::product::response::ScanBudget,
) -> Option<Box<Error>> {
    let unsafe_body = !screen.is_clean()
        || (screen == crate::wire::product::response::Screen::CleanNotFound
            && crate::wire::product::screened_discovery_stream(body, known, sent, true, budget)
                .is_none())
        || (op == "pricing.GetQuote"
            && [known, sent].into_iter().any(|credentials| {
                crate::wire::product::response::BodyMatcher::shared(credentials, budget)
                    .error_text_reflects(&crate::model::wire::go_json(body))
            }));
    unsafe_body.then(|| invalid(op, status.as_u16()))
}

fn check_response(op: &Operation, response: &sender::Response) -> Result<(), Box<Error>> {
    if op.success.contains(&response.status) {
        return Ok(());
    }
    response
        .classify(op.id, op.success, (true, op.sensitive, op.retry), false)
        .map(drop)
}

pub(crate) async fn exchange_with_sources_and_attempt(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    req: Request<'_>,
    sources: &SourceSet,
    attempt_check: Option<AttemptCheck<'_>>,
) -> Result<Projection, Box<Error>> {
    let operation = req.operation;
    exchange_validated_with_attempt(
        session,
        ctx,
        evidence,
        req,
        None,
        (operation, |_| Ok(()), CatalogueGuard::Projected(sources)),
        attempt_check,
    )
    .await
    .and_then(ExchangeDocument::projection)
    .map(|(raw, _)| raw)
}

pub(crate) async fn exchange_with_sources(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    req: Request<'_>,
    sources: &SourceSet,
) -> Result<Projection, Box<Error>> {
    exchange_with_sources_and_attempt(session, ctx, evidence, req, sources, None).await
}

pub(crate) async fn exchange_direct_response_with_sources(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    req: Request<'_>,
    sources: &SourceSet,
) -> Result<sender::Response, Box<Error>> {
    if matches!(req.product, Product::Monitor { .. }) {
        return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
    }
    let pricing_quote =
        req.operation == "pricing.GetQuote" && matches!(req.product, Product::Portal);
    let base = req
        .product
        .endpoint(session)
        .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
    let region = match req.product {
        Product::Storage(region) => region,
        _ => None,
    };
    let headers = region.map(|id| [("region", id), ("region_id", id)]);
    let options = Options {
        response_guard: Some(guard_discovery),
        identifier_paths: if matches!(req.product, Product::Storage(_)) && req.body.is_some() {
            super::input::STORAGE_IDENTIFIERS
        } else {
            &[]
        },
        headers: headers.as_ref().map_or(&[], |headers| headers.as_slice()),
        ..Options::with_sources(sources)
    };
    let operation = Operation {
        id: req.operation,
        template: req.template,
        method: if req.body.is_some() {
            Method::POST
        } else {
            Method::GET
        },
        class: Classification::Read,
        retry: Retry::Repeatable,
        success: &[StatusCode::OK],
        cap: 1 << 20,
        allow_recovery: true,
        allow_empty: false,
        no_output: false,
        keep_status: pricing_quote,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: false,
        reflection: if evidence.guards_reads() {
            operation::Reflection::Guard
        } else {
            operation::Reflection::Redact
        },
        no_redirect: pricing_quote,
        report_redirect: pricing_quote,
        retry_config: retry::Config::default(),
    };
    let body = req
        .body
        .map(crate::model::sorted_value::to_vec)
        .transpose()
        .map_err(|_| Box::new(Error::new(ErrorClass::InvalidInput)))?
        .map_or_else(Bytes::new, Bytes::from);
    let mut jitter = || session.retry_jitter();
    let runtime = session.runtime(ctx, &mut jitter)?;
    let reply = operation::execute_raw(
        runtime,
        base,
        &operation,
        &options,
        req.path,
        req.query,
        RouteAuth::Bearer(session.bearer_source()),
        body,
        evidence,
    )
    .await
    .map_err(|failure| Box::new(failure.into_parts().0))?;
    check_response(&operation, &reply)?;
    Ok(reply)
}

pub(super) async fn exchange_validated(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    req: Request<'_>,
    pacing: &Pacing,
    (validation_op, guard, check_budget): (
        &'static str,
        CatalogueGuard<'_>,
        impl FnOnce(usize) -> Result<(), Box<Error>>,
    ),
) -> Result<ExchangeDocument, Box<Error>> {
    exchange_validated_with_attempt(
        session,
        ctx,
        evidence,
        req,
        Some(pacing),
        (validation_op, check_budget, guard),
        None,
    )
    .await
}

#[derive(Clone, Copy)]
pub(super) enum CatalogueGuard<'a> {
    Declared(&'a SourceSet),
    Projected(&'a SourceSet),
}

async fn exchange_validated_with_attempt(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    req: Request<'_>,
    pacing: Option<&Pacing>,
    (validation_op, check_budget, guard): (
        &'static str,
        impl FnOnce(usize) -> Result<(), Box<Error>>,
        CatalogueGuard<'_>,
    ),
    attempt_check: Option<AttemptCheck<'_>>,
) -> Result<ExchangeDocument, Box<Error>> {
    let direct = pacing.is_none();
    let monitor_log =
        matches!(req.product, Product::Monitor { .. }) && monitor::is_log_price(req.operation);
    let bound_catalogue = matches!(guard, CatalogueGuard::Declared(_));
    if bound_catalogue && (direct || matches!(req.product, Product::Monitor { .. })) {
        return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
    }
    let pricing_quote =
        direct && req.operation == "pricing.GetQuote" && matches!(req.product, Product::Portal);
    let no_redirect = !direct
        || pricing_quote
        || matches!(
            req.product,
            Product::Monitor {
                no_redirect: true,
                ..
            }
        );
    let base = req
        .product
        .endpoint(session)
        .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
    let region = match req.product {
        Product::Storage(region) => region,
        _ => None,
    };
    let headers = region.map(|id| [("region", id), ("region_id", id)]);
    let sources = match guard {
        CatalogueGuard::Declared(sources) | CatalogueGuard::Projected(sources) => sources,
    };
    let options = Options {
        pacing,
        attempt_check,
        response_guard: (!direct).then_some(guard_catalogue),
        catalogue_stream: !direct,
        keep_catalogue_receipt: bound_catalogue,
        identifier_paths: if matches!(req.product, Product::Storage(_)) && req.body.is_some() {
            super::input::STORAGE_IDENTIFIERS
        } else {
            &[]
        },
        headers: headers.as_ref().map_or(&[], |headers| headers.as_slice()),
        ..Options::with_sources(sources)
    };
    let operation = Operation {
        id: req.operation,
        template: req.template,
        method: if req.body.is_some() {
            Method::POST
        } else {
            Method::GET
        },
        class: Classification::Read,
        retry: Retry::Repeatable,
        success: &[StatusCode::OK],
        cap: if direct && !monitor_log {
            1 << 20
        } else {
            8 << 20
        },
        allow_recovery: true,
        allow_empty: false,
        no_output: false,
        keep_status: pricing_quote,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: !direct,
        reflection: if direct && evidence.guards_reads() {
            operation::Reflection::Guard
        } else {
            operation::Reflection::Redact
        },
        no_redirect,
        report_redirect: no_redirect,
        retry_config: retry::Config::default(),
    };
    let body = req
        .body
        .map(crate::model::sorted_value::to_vec)
        .transpose()
        .map_err(|_| Box::new(Error::new(ErrorClass::InvalidInput)))?
        .map_or_else(Bytes::new, Bytes::from);
    let mut jitter = || session.retry_jitter();
    let runtime = session.runtime(ctx, &mut jitter)?;
    if let Product::Monitor { identifiers, .. } = req.product {
        return monitor::exchange(
            runtime,
            base,
            &operation,
            req,
            body,
            evidence,
            (session.bearer_source(), identifiers, options.sources),
        )
        .await
        .and_then(|raw| {
            let raw_len = raw.get().len();
            check_budget(raw_len)?;
            Ok(ExchangeDocument::Projection(
                Projection::new(raw, None),
                raw_len,
            ))
        });
    }
    let source = session.bearer_source();
    if bound_catalogue {
        let reply = operation::execute_raw(
            runtime,
            base,
            &operation,
            &options,
            req.path,
            req.query,
            RouteAuth::Bearer(source),
            body,
            evidence,
        )
        .await
        .map_err(|failure| Box::new(failure.into_parts().0))?;
        reply.classify(
            operation.id,
            operation.success,
            (true, operation.sensitive, operation.retry),
            false,
        )?;
        return Ok(ExchangeDocument::Source(Box::new(reply)));
    }
    let (status, raw, raw_len, response) = if direct {
        let (status, document, response) = operation::execute_deferred_with_evidence::<Document>(
            runtime, base, &operation, &options, req.path, req.query, source, body, evidence,
        )
        .await
        .map_err(|failure| Box::new(failure.into_parts().0))?;
        (status, document.raw, document.raw_len, response)
    } else {
        let (status, document, response) =
            operation::execute_deferred_with_evidence::<DiscoveryDocument>(
                runtime, base, &operation, &options, req.path, req.query, source, body, evidence,
            )
            .await
            .map_err(|failure| Box::new(failure.into_parts().0))?;
        (status, document.raw, document.raw_len, response)
    };
    let budget = check_budget(raw_len);
    #[cfg(any(test, feature = "test-support"))]
    if budget.is_err() {
        response.discard_flow();
    }
    budget?;
    let schema_error = || {
        Box::new(
            invalid(validation_op, status.as_u16())
                .screen_api(&|text| evidence.text_reflects(text)),
        )
    };
    let Some(raw) = raw else {
        #[cfg(any(test, feature = "test-support"))]
        response.discard_flow();
        return Err(schema_error());
    };
    if strict_json::validate(raw.get().as_bytes(), &[], raw.get().len()).is_err() {
        #[cfg(any(test, feature = "test-support"))]
        response.discard_flow();
        return Err(schema_error());
    }

    Ok(ExchangeDocument::Projection(
        Projection::new(raw, Some(response)),
        raw_len,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Response, Server, with_product_loopback};

    use crate::{Config, ConfigOptions, CredentialsProvider, Secret, Token};
    use std::{
        future::Future,
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    struct Rotate(AtomicBool);

    impl CredentialsProvider for Rotate {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
            Box::pin(async {
                let token = if self.0.load(Ordering::SeqCst) {
                    "toy-later-token"
                } else {
                    "toy-first-token"
                };
                Ok(Token::new(Secret::new(token), None))
            })
        }

        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(async {
                self.0.store(true, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    fn catalogue_config(server: &Server, provider: Arc<dyn CredentialsProvider>) -> Config {
        Config::new(with_product_loopback(
            crate::testing::Product::Vserver,
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_credentials_provider(provider),
            server,
        ))
        .unwrap()
    }

    fn reply(status: &str, body: &str) -> Response {
        Response::Http {
            status: status.into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        }
    }

    fn volume_parents_request<'a>(path: &'a [&'a str]) -> Request<'a> {
        Request {
            operation: crate::quote::catalog::PARENTS,
            template: "v1/{}/volume_type_zones",
            product: Product::Regional,
            path,
            query: &[],
            body: None,
        }
    }

    #[tokio::test]
    async fn over_budget_volume_parent_reply_precedes_duplicate_key_error() {
        let parent = format!(
            r#"{{"volumeTypeZones":[],"volumeTypeZones":[{{"id":"{}"}}]}}"#,
            "a".repeat(4 << 10)
        );
        let server = Server::start(vec![
            reply(
                "200 OK",
                include_str!("../../tests/fixtures/compute/price-zones.json"),
            ),
            reply(
                "200 OK",
                include_str!("../../tests/fixtures/compute/price-platforms.json"),
            ),
            reply(
                "200 OK",
                include_str!("../../tests/fixtures/compute/price-families.json"),
            ),
            reply(
                "200 OK",
                include_str!("../../tests/fixtures/compute/price-flavors.json"),
            ),
            reply("200 OK", &parent),
        ]);
        let config = Config::new(with_product_loopback(
            crate::testing::Product::Vserver,
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_project_id("project-1".into())
                .with_static_token(Secret::new("toy-token"))
                .with_clock(crate::testing::retry_clock()),
            &server,
        ))
        .unwrap();
        config
            .session()
            .test_retained_byte_limit
            .set(4 << 10)
            .unwrap();
        let error = crate::compute::Client::new(&config)
            .list_flavor_prices(
                &RequestContext::new().0,
                crate::compute::ListFlavorPricesInput {
                    zone_id: "zone-1".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 5);
        assert_eq!(error.error().class(), ErrorClass::EstimateLimit);
    }

    #[tokio::test]
    async fn paced_catalogue_refuses_trailing_success_values() {
        use crate::quote::catalog::{Catalog, PARENTS};

        for trailing in ["", r#" {"extra":"clean"}"#] {
            let body = format!(r#"{{"volumeTypeZones":[{{"id":"parent-1"}}]}}{trailing}"#);
            let server = Server::start(vec![reply("200 OK", &body), reply("200 OK", &body)]);
            let config = catalogue_config(&server, Arc::new(Rotate(AtomicBool::new(false))));
            let context = RequestContext::new().0;
            let mut catalog = Catalog::new(config.session(), &context, 2);
            let retained = catalog
                .volume_parents_source("project-1", PARENTS, &SourceSet::default())
                .await;
            let declared = catalog
                .guard_source(
                    volume_parents_request(&["project-1"]),
                    PARENTS,
                    &SourceSet::default(),
                    |raw| crate::quote::catalog::volume::decode_volume_parents(PARENTS, raw),
                )
                .await;
            assert_eq!(server.requests(), 2);
            for outcome in [retained.map(drop), declared.map(drop)] {
                if trailing.is_empty() {
                    outcome.unwrap();
                } else {
                    let error = outcome.unwrap_err();
                    let api = error.api_error().unwrap();
                    assert_eq!(api.status(), Some(200));
                    assert_eq!(api.code(), "InvalidResponse");
                    assert_eq!(api.message(), "response failed to decode; body withheld");
                }
            }
        }
    }

    #[tokio::test]
    async fn quote_projection_ignores_dropped_fields_before_independent_request() {
        use crate::quote::catalog::Catalog;
        let server = Server::start(vec![
            reply(
                "200 OK",
                r#"{"optimumPrice":1000,"ignored":"independent-value"}"#,
            ),
            reply("200 OK", r#"{"optimumPrice":2000}"#),
        ]);
        let config = catalogue_config(&server, Arc::new(Rotate(AtomicBool::new(false))));
        let ctx = RequestContext::new().0;
        let result = RequestContext::with_response_screening(async {
            let mut catalog = Catalog::new(config.session(), &ctx, 2);
            for path in [&[][..], &["independent-value"][..]] {
                let raw = catalog
                    .exchange(Request {
                        operation: "pricing.GetQuote",
                        template: if path.is_empty() {
                            "v1/price"
                        } else {
                            "v1/price/{}"
                        },
                        product: Product::Regional,
                        path,
                        query: &[],
                        body: None,
                    })
                    .await?;
                raw.decode(|raw| {
                    let value = crate::quote::catalog::value("pricing.GetQuote", raw)?;
                    crate::quote::request::decode::monthly("pricing.GetQuote", &value)
                })?;
            }
            Ok::<_, Box<Error>>(())
        })
        .await;
        assert_eq!(server.requests(), 2);
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn direct_quote_projection_ignores_dropped_fields_before_independent_request() {
        let server = Server::start(vec![
            reply(
                "200 OK",
                r#"{"optimumPrice":1000,"ignored":"independent-value"}"#,
            ),
            reply("200 OK", r#"{"optimumPrice":2000}"#),
        ]);
        let config = catalogue_config(&server, Arc::new(Rotate(AtomicBool::new(false))));
        let ctx = RequestContext::new().0;
        let result = RequestContext::with_response_screening(async {
            let mut evidence = Evidence::new();
            for path in [&[][..], &["independent-value"][..]] {
                let raw = exchange_with_sources(
                    config.session(),
                    &ctx,
                    &mut evidence,
                    Request {
                        operation: "pricing.GetQuote",
                        template: if path.is_empty() {
                            "v1/price"
                        } else {
                            "v1/price/{}"
                        },
                        product: Product::Regional,
                        path,
                        query: &[],
                        body: None,
                    },
                    &SourceSet::default(),
                )
                .await?;
                raw.decode(|raw| {
                    let value = crate::quote::catalog::value("pricing.GetQuote", raw)?;
                    crate::quote::request::decode::monthly("pricing.GetQuote", &value)
                })?;
            }
            Ok::<_, Box<Error>>(())
        })
        .await;
        assert_eq!(server.requests(), 2);
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn catalogue_source_ignores_dropped_fields_in_later_request() {
        use crate::quote::catalog::{Catalog, PARENTS};

        let server = Server::start(vec![
            reply(
                "200 OK",
                r#"{"volumeTypeZones":[{"id":"parent-1","ignored":"independent-value"}]}"#,
            ),
            reply("200 OK", r#"{"volumeTypeZones":[]}"#),
        ]);
        let config = catalogue_config(&server, Arc::new(Rotate(AtomicBool::new(false))));
        let context = RequestContext::new().0;
        let result = crate::testing::flow_check_scope(
            "catalogue dropped field",
            &[],
            None,
            RequestContext::with_response_screening(async {
                let mut catalog = Catalog::new(config.session(), &context, 2);
                catalog
                    .guard_source(
                        volume_parents_request(&["project-1"]),
                        PARENTS,
                        &SourceSet::default(),
                        |raw| crate::quote::catalog::volume::decode_volume_parents(PARENTS, raw),
                    )
                    .await
                    .unwrap();
                catalog
                    .guard_source(
                        volume_parents_request(&["independent-value"]),
                        PARENTS,
                        &SourceSet::default(),
                        |raw| crate::quote::catalog::volume::decode_volume_parents(PARENTS, raw),
                    )
                    .await
            }),
        )
        .await;
        assert_eq!(server.requests(), 2);
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn catalogue_source_refuses_retry_after_refresh() {
        use crate::quote::catalog::{Catalog, PARENTS, TYPES, VolumeType, array, value};

        for (unused, declared, expected) in [
            ("toy-later-token", true, 2),
            ("clean", true, 3),
            ("clean", false, 1),
        ] {
            let parents =
                format!(r#"{{"volumeTypeZones":[{{"id":"parent-1","description":"{unused}"}}]}}"#);
            let server = Server::start(vec![
                reply("200 OK", &parents),
                reply("401 Unauthorized", "{}"),
                reply("200 OK", r#"{"volumeTypes":[]}"#),
            ]);
            let config = catalogue_config(&server, Arc::new(Rotate(AtomicBool::new(false))));
            let (context, _) = RequestContext::new();
            let result = crate::testing::flow_check_scope(
                "catalogue source on retry",
                &[TYPES],
                None,
                RequestContext::with_response_screening(async {
                    let mut catalog = Catalog::new(config.session(), &context, 3);
                    let parents = catalog
                        .guard_source(
                            volume_parents_request(&["project-1"]),
                            PARENTS,
                            &SourceSet::default(),
                            |raw| {
                                crate::quote::catalog::volume::decode_volume_parents(PARENTS, raw)
                            },
                        )
                        .await?;
                    let parent = &parents.recheck(&catalog.evidence)?[0].id;
                    let empty = SourceSet::default();
                    let sources = if declared { parents.sources()? } else { &empty };
                    catalog
                        .guard_source(
                            Request {
                                operation: TYPES,
                                template: "v1/{}/{}/volume_types",
                                product: Product::Regional,
                                path: &["project-1", parent],
                                query: &[],
                                body: None,
                            },
                            TYPES,
                            sources,
                            |raw| {
                                let rows: Vec<VolumeType> = array(
                                    TYPES,
                                    &value(TYPES, raw)?,
                                    Some("volumeTypes"),
                                    &["id"],
                                )?;
                                let count = rows.len();
                                Ok((rows, count))
                            },
                        )
                        .await
                        .map(drop)
                }),
            )
            .await;
            assert_eq!(server.requests(), expected);
            assert_eq!(result.is_ok(), expected == 3);
            if let Err(error) = result {
                assert!(!format!("{error:?} {error}").contains(unused));
                if !declared {
                    assert_eq!(error.api_error().unwrap().code(), "ResponseSourceCheck");
                }
            }
        }
    }

    #[tokio::test]
    async fn paced_catalogue_refuses_lone_case_fields() {
        use crate::quote::catalog::{Catalog, PARENTS};

        for (field, accepted) in [("Description", false), ("description", true)] {
            let body =
                format!(r#"{{"volumeTypeZones":[{{"id":"parent-1","{field}":"description"}}]}}"#);
            let server = Server::start(vec![reply("200 OK", &body)]);
            let config = catalogue_config(&server, Arc::new(Rotate(AtomicBool::new(false))));
            let (context, _) = RequestContext::new();
            let result = Catalog::new(config.session(), &context, 1)
                .guard_source(
                    volume_parents_request(&["project-1"]),
                    PARENTS,
                    &SourceSet::default(),
                    |raw| crate::quote::catalog::volume::decode_volume_parents(PARENTS, raw),
                )
                .await;
            assert_eq!(result.is_ok(), accepted);
            assert_eq!(server.requests(), 1);
        }
    }

    #[tokio::test]
    async fn paced_catalogue_redirect_is_terminal() {
        use crate::quote::catalog::{Catalog, PARENTS};

        let server = Server::start(vec![
            Response::Raw(
                b"HTTP/1.1 302 Found\r\nLocation: /catalog\r\nContent-Length: 2\r\n\r\n{}".to_vec(),
            ),
            reply("200 OK", r#"{"volumeTypeZones":[]}"#),
        ]);
        let config = catalogue_config(&server, Arc::new(Rotate(AtomicBool::new(false))));
        let (context, _) = RequestContext::new();
        let Err(error) = Catalog::new(config.session(), &context, 3)
            .guard_source(
                volume_parents_request(&["project-1"]),
                PARENTS,
                &SourceSet::default(),
                |raw| crate::quote::catalog::volume::decode_volume_parents(PARENTS, raw),
            )
            .await
        else {
            panic!("expected terminal redirect");
        };
        assert!(operation::TerminalGuardRedirect::is_in(&error));
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn volume_catalogue_receipts_are_rechecked_after_token_refresh() {
        for (trailing, expected) in [("toy-later-token", 2), ("clean", 3)] {
            let zones = format!(
                r#"{{"data":[{{"uuid":"zone-1","name":"HCM","isEnabled":true,"description":"{trailing}"}}]}}"#
            );
            let server = Server::start(vec![
                reply("200 OK", &zones),
                reply("401 Unauthorized", "{}"),
                reply("200 OK", r#"{"volumeTypeZones":[]}"#),
            ]);
            let options = ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_credentials_provider(Arc::new(Rotate(AtomicBool::new(false))));
            let config = Config::new(with_product_loopback(
                crate::testing::Product::Vserver,
                options,
                &server,
            ))
            .unwrap();
            let (context, _) = RequestContext::new();
            let result = crate::wire::product::exit::scope(async {
                let mut catalog =
                    crate::quote::catalog::Catalog::new(config.session(), &context, 3);
                let zones = catalog
                    .zones_source("project-1", "volume.ListVolumePrices")
                    .await?;
                catalog
                    .volume_parents_source("project-1", "volume.ListVolumePrices", zones.sources()?)
                    .await
            })
            .await;
            assert_eq!(result.is_ok(), expected == 3);
            assert_eq!(server.requests(), expected);
        }
    }

    #[tokio::test]
    async fn paced_catalog_reports_the_refused_redirect() {
        let server = Server::start(vec![Response::Raw(
            b"HTTP/1.1 302 Found\r\nLocation: /catalog\r\nContent-Length: 2\r\n\r\n{}".to_vec(),
        )]);
        let options = crate::ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(crate::Secret::new("toy-token"));
        let config = crate::Config::new(with_product_loopback(
            crate::testing::Product::Vserver,
            options,
            &server,
        ))
        .unwrap();
        let (context, _) = RequestContext::new();
        let error = crate::quote::catalog::Catalog::new(config.session(), &context, 4)
            .zones_source("project-1", "portal.ListZones")
            .await
            .err()
            .unwrap();
        let api = error.api_error().unwrap();
        assert_eq!(
            (api.status(), api.code(), api.message()),
            (Some(302), "", "Found")
        );
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn unrelated_dirty_receipt_does_not_block_paced_catalog_exchange() {
        use crate::quote::catalog::Catalog;
        use crate::wire::product::exit;

        let server = Server::start(vec![reply("200 OK", r#"{"optimumPrice":1000}"#)]);
        let config = Config::new(with_product_loopback(
            crate::testing::Product::Portal,
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("toy-paced-token")),
            &server,
        ))
        .unwrap();
        let (context, _) = RequestContext::new();
        let body = crate::quote::input::public_ip("public");
        exit::scope(async {
            let mut catalog = Catalog::new(config.session(), &context, 2);
            let _unrelated = catalog
                .evidence
                .retain_test_receipt("unrelated.Read", br#"{"note":"toy-paced-token"}"#)
                .unwrap();
            let raw = catalog
                .exchange(Request {
                    operation: "pricing.GetQuote",
                    template: "v1/price",
                    product: Product::Portal,
                    path: &[],
                    query: &[],
                    body: Some(&body),
                })
                .await
                .unwrap();
            let price = raw
                .decode(|raw| {
                    let value = crate::quote::catalog::value("pricing.GetQuote", raw)?;
                    crate::quote::request::decode::monthly("pricing.GetQuote", &value)
                })
                .unwrap();
            assert_eq!(price.monthly_price, Some(1000.0));
        })
        .await;
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn direct_response_with_sources_rechecks_declared_sources_and_binds_receipt() {
        use crate::quote::catalog::{Catalog, PARENTS};
        use crate::wire::product::exit;

        for (note, expected) in [("toy-later-token", 2), ("clean", 3)] {
            let parents =
                format!(r#"{{"volumeTypeZones":[{{"id":"parent-1","description":"{note}"}}]}}"#);
            let server = Server::start(vec![
                reply("200 OK", &parents),
                reply("401 Unauthorized", "{}"),
                reply("200 OK", r#"{"optimumPrice":1000,"properties":[]}"#),
            ]);
            let config = Config::new(with_product_loopback(
                crate::testing::Product::Portal,
                with_product_loopback(
                    crate::testing::Product::Vserver,
                    ConfigOptions::default()
                        .with_region("hcm-3".into())
                        .with_credentials_provider(Arc::new(Rotate(AtomicBool::new(false)))),
                    &server,
                ),
                &server,
            ))
            .unwrap();
            let (context, _) = RequestContext::new();
            let body = crate::quote::input::public_ip("public");
            let result = exit::scope(async {
                let mut catalog = Catalog::new(config.session(), &context, 3);
                let parents = catalog
                    .guard_source(
                        volume_parents_request(&["project-1"]),
                        PARENTS,
                        &SourceSet::default(),
                        |raw| crate::quote::catalog::volume::decode_volume_parents(PARENTS, raw),
                    )
                    .await?;
                let reply = exchange_direct_response_with_sources(
                    config.session(),
                    &context,
                    &mut catalog.evidence,
                    Request {
                        operation: "pricing.GetQuote",
                        template: "v1/price",
                        product: Product::Portal,
                        path: &[],
                        query: &[],
                        body: Some(&body),
                    },
                    parents.sources()?,
                )
                .await?;
                reply.decode_source(&catalog.evidence, |raw| {
                    let text = std::str::from_utf8(raw).unwrap().to_owned();
                    Ok(text)
                })
            })
            .await;
            assert_eq!(server.requests(), expected);
            assert_eq!(result.is_ok(), expected == 3);
        }
    }
}
