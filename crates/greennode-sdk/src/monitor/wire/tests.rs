mod projections;
mod quota_projections;

use crate::testing::Server;
use crate::{Config, ConfigOptions, EndpointOverrides, RequestContext, Secret};

#[tokio::test]
async fn dashboard_oversized_redirect_keeps_the_bare_limit_error() {
    let server = Server::start(vec![Server::oversized("302 Found")]);
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-dashboard-token"))
            .with_endpoint_overrides(EndpointOverrides {
                monitor: Some(server.origin.clone()),
                ..Default::default()
            }),
    )
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    let (ctx, _) = RequestContext::new();
    let failure = crate::monitor::Client::new(&config)
        .list_dashboards(&ctx, Default::default())
        .await
        .unwrap_err();
    assert!(failure.error().is_body_too_large());
    assert!(failure.error().api_error().is_none());
    assert_eq!(
        failure.error().to_string(),
        "transport: response body exceeds limit"
    );
}

#[tokio::test]
async fn monitor_active_interruptions_keep_the_service_envelope() {
    use crate::quote::request::{self, Product, Request};
    use crate::testing::{Response, ResponseBodyClock};
    use crate::{ErrorClass, monitor};
    use std::{sync::Arc, time::Duration};

    let mut mismatches = Vec::new();
    for (op, message) in [
        (
            "monitor.GetCheckAlarm",
            "check alarm request failed; response withheld",
        ),
        (
            "monitor.QuoteCreateSyntheticQuota",
            "quota response withheld",
        ),
    ] {
        for end in [ErrorClass::Cancelled, ErrorClass::DeadlineExceeded] {
            for stage in ["headers", "body", "backoff"] {
                let clock = Arc::new(ResponseBodyClock::new());
                let (head, request_sent) = tokio::sync::oneshot::channel();
                let response = match stage {
                    "body" => Response::Stall(head, 10),
                    "backoff" => Response::Http {
                        status: "429 Too Many Requests".into(),
                        headers: vec![
                            ("Retry-After".into(), "1".into()),
                            ("Content-Length".into(), "0".into()),
                        ],
                        body: Vec::new(),
                    },
                    _ => Response::StallBeforeHead(head),
                };
                let server = Server::start(vec![response]);
                let config = Config::new(
                    ConfigOptions::default()
                        .with_region("hcm-3".into())
                        .with_static_token(Secret::new("toy-monitor-token"))
                        .with_clock(clock.clone())
                        .with_endpoint_overrides(EndpointOverrides {
                            monitor: Some(server.origin.clone()),
                            ..Default::default()
                        }),
                )
                .unwrap();
                config
                    .session()
                    .set_test_product_root(server.root_der.clone());
                let (ctx, cancel) = RequestContext::new();
                let work = async {
                    if op == "monitor.GetCheckAlarm" {
                        monitor::Client::new(&config)
                            .get_check_alarm(&ctx, monitor::GetCheckAlarmInput::new("check-1"))
                            .await
                            .unwrap_err()
                            .into_parts()
                            .0
                    } else {
                        *request::exchange_with_sources(
                            config.session(),
                            &ctx,
                            &mut super::Evidence::new(),
                            Request {
                                operation: op,
                                template: "billing-api/v2/synthetic/prices/created-price",
                                product: Product::Monitor {
                                    identifiers: &[],
                                    no_redirect: true,
                                },
                                body: Some(&serde_json::json!({})),
                                path: &[],
                                query: &[],
                            },
                            &super::SourceSet::default(),
                        )
                        .await
                        .unwrap_err()
                    }
                };
                let interrupt = async {
                    match stage {
                        "body" => clock.started().await,
                        "backoff" => clock.wait_for_one_second_retry().await,
                        _ => request_sent.await.unwrap(),
                    }
                    if end == ErrorClass::Cancelled {
                        cancel.cancel();
                    } else {
                        clock.advance(Duration::from_secs(120));
                    }
                };
                let (error, ()) = tokio::time::timeout(Duration::from_secs(60), async {
                    tokio::join!(work, interrupt)
                })
                .await
                .unwrap();
                if error.class() != end
                    || !error.has_identity(end)
                    || !error.api_error().is_some_and(|api| {
                        (api.operation(), api.status(), api.code(), api.message())
                            == (op, None, "InvalidResponse", message)
                    })
                {
                    mismatches.push((op, end, stage));
                }
                assert_eq!(server.requests(), 1);
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "unexpected interruption outcomes: {mismatches:?}"
    );
}

#[tokio::test]
async fn quota_cancellation_during_tls_keeps_the_service_envelope() {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-monitor-token"))
            .with_endpoint_overrides(EndpointOverrides {
                monitor: Some(format!("https://{address}")),
                ..Default::default()
            }),
    )
    .unwrap();
    let (ctx, cancel) = RequestContext::new();
    let client = crate::monitor::Client::new(&config);
    let work = client.list_synthetic_packages(&ctx, crate::monitor::ListSyntheticPackagesInput);
    tokio::pin!(work);
    let handshake = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.read_exact(&mut [0]).await.unwrap();
        stream
    };
    let stream = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        tokio::select! { stream = handshake => stream, _ = &mut work => panic!("request ended before TLS cancellation") }
    }).await.unwrap();
    cancel.cancel();
    let failure = work.await.unwrap_err();
    drop(stream);
    let error = failure.error();
    assert!(error.has_identity(crate::ErrorClass::Cancelled));
    let api = error.api_error().unwrap();
    assert_eq!(
        (api.operation(), api.status(), api.code(), api.message()),
        (
            "monitor.ListSyntheticPackages",
            None,
            "InvalidResponse",
            "quota response withheld"
        )
    );
}

mod remaining {
    use super::super::{Family, Read, failure};
    use crate::testing::{Product, Response, Server, with_product_loopback};
    use crate::wire::product::{evidence::Evidence, exit, sender::SentCredentials};
    use crate::{
        Config, ConfigOptions, ErrorClass, Failure, RequestContext, Secret, WriteDispatch,
    };

    fn canary(index: usize) -> Secret {
        Secret::new(format!(
            "toy-monitor-{index:04}-{}{index:08x}",
            "x".repeat(90)
        ))
    }

    async fn read_at_credential_limit(
        prior: usize,
        bearer: Secret,
        response: Response,
    ) -> (Failure<()>, usize, bool) {
        let server = Server::start(vec![response]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(bearer);
        let client = crate::monitor::Client::new(
            &Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap(),
        );
        let read = Read {
            id: "monitor.ListCheckAlarmHistory",
            route: "test",
            limit: 16,
            family: Family::CheckAlarm,
        };
        let (ctx, _) = RequestContext::new();
        exit::scope(async {
            let mut credentials = SentCredentials::default();
            for i in 0..prior {
                let bearer = canary(i);
                credentials.record_bearer(&bearer);
                credentials.record_wire(&Secret::new(format!("Bearer {}", bearer.expose_secret())));
            }
            assert!(
                exit::current_index()
                    .unwrap()
                    .admit(&credentials, false)
                    .is_some()
            );
            let mut evidence = Evidence::from_credentials(&credentials);
            let result: Result<(), Failure<()>> = exit::finish!("", async {
                client
                    .read_projected(&ctx, &read, &[], &[], &mut evidence, |_, _| Ok(()))
                    .await
                    .map_err(failure)
            });
            (
                result.unwrap_err(),
                server.requests(),
                exit::admission_exhausted(),
            )
        })
        .await
    }

    fn oversized(status: &str) -> Response {
        Response::Http {
            status: status.into(),
            headers: vec![("Content-Length".into(), "64".into())],
            body: vec![b'x'; 64],
        }
    }

    #[tokio::test]
    async fn check_alarm_failed_request_retains_safe_status_at_credential_limit() {
        let (failure, requests, exhausted) =
            read_at_credential_limit(255, canary(255), oversized("404 Not Found")).await;
        assert_eq!(requests, 1);
        assert!(!exhausted);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
        let api = failure.error().api_error().unwrap();
        assert_eq!(api.status(), Some(404));
        assert_eq!(api.code(), "NotFound");
        assert_eq!(
            api.message(),
            "check alarm request failed; response withheld"
        );
    }

    #[tokio::test]
    async fn check_alarm_limit_screens_observed_status_against_credentials() {
        let (failure, requests, exhausted) =
            read_at_credential_limit(255, Secret::new("404"), oversized("404 Not Found")).await;
        assert_eq!(requests, 1);
        assert!(!exhausted);
        let api = failure.error().api_error().unwrap();
        assert_eq!(api.observed_status(), Some(404));
        assert_eq!(api.status(), None);
    }

    #[tokio::test]
    async fn check_alarm_limit_distinguishes_overflow_and_truncated_body() {
        for (response, expected) in [
            (oversized("200 OK"), Some(200)),
            (
                Response::RawClose(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{}"
                        .to_vec(),
                ),
                None,
            ),
        ] {
            let (failure, requests, exhausted) =
                read_at_credential_limit(255, canary(255), response).await;
            assert_eq!(requests, 1);
            assert!(!exhausted);
            assert_eq!(failure.error().api_error().unwrap().status(), expected);
            assert_eq!(failure.error().is_body_too_large(), expected.is_some());
        }
    }

    #[tokio::test]
    async fn check_alarm_refuses_the_257th_credential_before_dispatch() {
        let (failure, requests, exhausted) =
            read_at_credential_limit(256, canary(256), oversized("404 Not Found")).await;
        assert_eq!(requests, 0);
        assert!(exhausted);
        assert_eq!(failure.error().class(), ErrorClass::Api);
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "InvalidResponse"
        );
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
    }
}

#[tokio::test]
async fn resumed_monitor_read_must_declare_the_attached_cached_sources() {
    use super::{Family, Read, ReadGuards};
    use crate::monitor::Client;
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    use crate::wire::product::{evidence::Evidence, exit, guard::SourceSet};

    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let server = Server::start(vec![
        response(r#"{"id":"fixture-cached-id"}"#),
        response("{}"),
    ]);
    let config = Config::new(with_product_loopback(
        Product::Monitor,
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("fixture-cache-bearer")),
        &server,
    ))
    .unwrap();
    let client = Client::new(&config);
    let (ctx, _) = RequestContext::new();
    let read = Read {
        id: "monitor.TestCachedProducer",
        route: "fixture/source",
        limit: 1024,
        family: Family::Plain { strict: true },
    };
    let (producer, cached) = flow_check_scope(
        "monitor_cached_source_producer",
        &[],
        None,
        exit::scope(async {
            let (producer, sources) = client
                .read_source(
                    &ctx,
                    &read,
                    (&[], &[]),
                    &mut Evidence::new(),
                    ReadGuards::default(),
                    |raw, _| Ok(serde_json::from_str::<serde_json::Value>(raw.get()).unwrap()),
                )
                .await
                .unwrap();
            (producer, sources.into_cached().unwrap())
        }),
    )
    .await;
    let id = producer["id"].as_str().unwrap();
    let consumer = Read {
        id: "monitor.TestCachedConsumer",
        route: "fixture/{}",
        ..read
    };
    for declared in [false, true] {
        let result = flow_check_scope(
            "monitor_cached_source_consumer",
            &[],
            None,
            exit::scope(async {
                let mut evidence = Evidence::new();
                let attached = cached.sources(&evidence).unwrap();
                let empty = SourceSet::default();
                let sources = if declared { &attached } else { &empty };
                client
                    .read_status_projected(
                        &ctx,
                        &consumer,
                        (&[id], &[]),
                        &mut evidence,
                        ReadGuards {
                            sources: Some(sources),
                            ..ReadGuards::default()
                        },
                        |_, _| Ok(()),
                    )
                    .await
            }),
        )
        .await;
        assert_eq!(server.requests(), 1 + usize::from(declared));
        if declared {
            assert!(result.is_ok());
        } else {
            let Err(error) = result else {
                panic!("read with undeclared cached source reached the peer")
            };
            assert_eq!(error.api_error().unwrap().code(), "ResponseSourceCheck");
        }
    }
}
