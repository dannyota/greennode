use super::*;
use crate::wire::product::{evidence::Evidence, exit, guard::Guarded};

#[tokio::test]
async fn unrelated_dirty_receipt_does_not_block_pricing_quote() {
    let server = Server::start(vec![
        response(OK, r#"{"optimumPrice":120000,"properties":[]}"#),
        response(
            OK,
            r#"{"optimumPrice":120000,"originalPrice":120000,"discountPrice":0,"discountPercent":0,"properties":[]}"#,
        ),
    ]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let dirty = || {
        let mut evidence = Evidence::new();
        assert!(evidence.keep_guard_for_test(
            "unrelated.Read",
            format!(r#"{{"note":"{CANARY}"}}"#).as_bytes(),
        ));
        Guarded::latest((), &evidence)
            .unwrap()
            .retain_carried(&mut evidence)
            .unwrap();
        evidence
    };
    exit::scope(async {
        let first = client
            .quote_with_evidence(&ctx, GetQuoteInput::new(RESOURCE_SERVER), &mut dirty())
            .await
            .unwrap();
        assert_eq!(first.optimum_price, 120_000.0);
        let mut evidence = dirty();
        let second = client
            .compute_quote_source(
                &ctx,
                GetQuoteInput::new(RESOURCE_SERVER),
                &mut evidence,
                true,
                &crate::wire::product::guard::SourceSet::default(),
            )
            .await
            .unwrap()
            .into_checked(&evidence)
            .unwrap();
        assert_eq!(second.optimum_price, 120_000.0);
    })
    .await;
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn quote_source_and_price_from_refuse_dirty_quote_and_allow_clean_write() {
    use crate::wire::product::{
        guard::{Guarded, SourceSet},
        operation::{self, Operation, Output, Reflection},
        options::{Options, Sources},
        redirect::{Classification, Retry},
        retry,
    };
    use crate::wire::strict_json::Shape;
    use crate::{CredentialsProvider, Token};
    use std::{
        future::{Future, ready},
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    const EARLY: &str = "toy-quote-early-token";
    const LATE: &str = "toy-quote-late-token";

    struct Rotate(AtomicUsize, &'static str);
    impl CredentialsProvider for Rotate {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<Token, crate::Error>> + Send + 'a>> {
            let value = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                EARLY
            } else {
                self.1
            };
            Box::pin(ready(Ok(Token::new(Secret::new(value), None))))
        }

        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
            Box::pin(ready(Ok(())))
        }
    }

    #[derive(Default, serde::Deserialize)]
    struct Ack {}
    impl Output for Ack {
        const SCHEMA: Shape<'static> = Shape::Any;
    }

    let write_op = Operation {
        id: "test.PaidOrder",
        template: "v1/order",
        method: http::Method::POST,
        class: Classification::Write,
        retry: Retry::Once,
        success: &[http::StatusCode::OK],
        cap: 1 << 20,
        allow_recovery: false,
        allow_empty: true,
        no_output: true,
        keep_status: false,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: true,
        reflection: Reflection::Redact,
        no_redirect: true,
        report_redirect: true,
        retry_config: retry::Config::default(),
    };

    for (quote_body, cap, late_token, expected_requests, expect_ok) in [
        (
            format!(r#"{{"optimumPrice":120000,"properties":[],"note":"{LATE}"}}"#),
            200_000.0,
            LATE,
            1,
            false,
        ),
        (
            r#"{"optimumPrice":120000,"properties":[],"note":"clean"}"#.to_owned(),
            200_000.0,
            LATE,
            2,
            true,
        ),
        (
            r#"{"optimumPrice":120000,"properties":[]}"#.to_owned(),
            543_210.0,
            "543210.00",
            1,
            false,
        ),
    ] {
        let server = Server::start(vec![response(OK, &quote_body), response(OK, "{}")]);
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_credentials_provider(Arc::new(Rotate(AtomicUsize::new(0), late_token)))
                .with_endpoint_overrides(EndpointOverrides {
                    portal: Some(server.origin.clone()),
                    ..Default::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let client = Client::new(&config);
        let (ctx, _) = RequestContext::new();
        let outcome = exit::scope(async {
            let mut evidence = Evidence::for_write();
            let quote = client
                .quote_source(
                    &ctx,
                    GetQuoteInput::new(RESOURCE_SERVER),
                    &mut evidence,
                    &SourceSet::default(),
                )
                .await
                .unwrap();
            assert!(Guarded::from_checkpoint((), &evidence, 0).is_err());
            let monthly = quote.recheck(&evidence).unwrap().optimum_price;
            let price = Guarded::price_from(&quote, &evidence, monthly, cap).unwrap();
            assert!(Guarded::from_checkpoint((), &evidence, 0).is_err());
            let price_sources = price.sources().unwrap().clone();
            let (checked_quoted, checked_cap) = price.into_checked(&evidence).unwrap();
            assert_eq!((checked_quoted, checked_cap), (120_000.0, cap));
            let base = config.session().endpoints().portal.as_ref().unwrap();
            let mut jitter = || config.session().retry_jitter();
            let runtime = config.session().runtime(&ctx, &mut jitter).unwrap();
            operation::execute_with_evidence::<Ack>(
                runtime,
                base,
                &write_op,
                &Options {
                    sources: Sources::Declared(&price_sources),
                    ..Options::DEFAULT
                },
                &[],
                &[],
                config.session().bearer_source(),
                bytes::Bytes::from_static(b"{}"),
                &mut evidence,
            )
            .await
        })
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(outcome.is_ok(), expect_ok);
        if let Err(failure) = outcome {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        }
    }

    let server = Server::start(vec![
        response(OK, r#"{"optimumPrice":120000,"properties":[]}"#),
        response(OK, "{}"),
        response(OK, "{}"),
    ]);
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new(EARLY))
            .with_endpoint_overrides(EndpointOverrides {
                portal: Some(server.origin.clone()),
                ..Default::default()
            }),
    )
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    let client = Client::new(&config);
    let (ctx, _) = RequestContext::new();
    exit::scope(async {
        let mut evidence = Evidence::for_write();
        let quote = client
            .quote_source(
                &ctx,
                GetQuoteInput::new(RESOURCE_SERVER),
                &mut evidence,
                &SourceSet::default(),
            )
            .await
            .unwrap();
        evidence.add_bearer(&Secret::new("120000 200000"));
        let monthly = quote.recheck(&evidence).unwrap().optimum_price;
        assert!(Guarded::price_from(&quote, &evidence, monthly, 200_000.0).is_err());

        let first = Guarded::price_from(&quote, &evidence, monthly, 250_000.0).unwrap();
        let second = Guarded::price_from(&quote, &evidence, monthly, 300_000.0).unwrap();
        let base = config.session().endpoints().portal.as_ref().unwrap();
        for price in [&first, &second] {
            let sources = price.sources().unwrap().clone();
            let mut jitter = || config.session().retry_jitter();
            let runtime = config.session().runtime(&ctx, &mut jitter).unwrap();
            operation::execute_with_evidence::<Ack>(
                runtime,
                base,
                &write_op,
                &Options {
                    sources: Sources::Declared(&sources),
                    ..Options::DEFAULT
                },
                &[],
                &[],
                config.session().bearer_source(),
                bytes::Bytes::from_static(b"{}"),
                &mut evidence,
            )
            .await
            .unwrap();
        }
    })
    .await;
    assert_eq!(server.requests(), 3);

    for (cap, expected_requests, expect_ok) in [(250_000.0, 1, false), (300_000.0, 2, true)] {
        let server = Server::start(vec![
            response(OK, r#"{"optimumPrice":120000,"properties":[]}"#),
            response(OK, "{}"),
        ]);
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new(EARLY))
                .with_endpoint_overrides(EndpointOverrides {
                    portal: Some(server.origin.clone()),
                    ..Default::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let client = Client::new(&config);
        let (ctx, _) = RequestContext::new();
        let outcome = exit::scope(async {
            let mut full = Evidence::for_write();
            full.add_operation_password(&Secret::new("250000"));
            let quote = client
                .quote_source(
                    &ctx,
                    GetQuoteInput::new(RESOURCE_SERVER),
                    &mut full,
                    &SourceSet::default(),
                )
                .await
                .unwrap();
            let monthly = quote.recheck(&full).unwrap().optimum_price;
            let smaller = Evidence::for_write();
            let price = Guarded::price_from(&quote, &smaller, monthly, cap).unwrap();
            let price_sources = price.sources().unwrap().clone();
            let base = config.session().endpoints().portal.as_ref().unwrap();
            let mut jitter = || config.session().retry_jitter();
            let runtime = config.session().runtime(&ctx, &mut jitter).unwrap();
            operation::execute_with_evidence::<Ack>(
                runtime,
                base,
                &write_op,
                &Options {
                    sources: Sources::Declared(&price_sources),
                    ..Options::DEFAULT
                },
                &[],
                &[],
                config.session().bearer_source(),
                bytes::Bytes::from_static(b"{}"),
                &mut full,
            )
            .await
        })
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(outcome.is_ok(), expect_ok);
        if let Err(failure) = outcome {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        }
    }
}
