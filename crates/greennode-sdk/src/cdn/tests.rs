mod classified_poll;
mod projections;
mod write_unauthorized;

use super::*;
use crate::testing::{Product, Response, Server, flow_check_scope, with_product_loopback};
use crate::wire::product::{evidence::Evidence, guard::SourceSet, operation::RefusedGuard};
use crate::{
    Clock, Config, ConfigOptions, EndpointOverrides, ErrorClass, Failure, RequestContext, Secret,
    TestClock, WriteDispatch,
};
use bytes::Bytes;
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;

struct RotatingKey {
    calls: AtomicUsize,
    after: usize,
    initial: Secret,
    late: Secret,
}

impl RotatingKey {
    fn next(&self) -> Secret {
        if self.calls.fetch_add(1, Ordering::Relaxed) < self.after {
            self.initial.clone()
        } else {
            self.late.clone()
        }
    }
}

tokio::task_local! {
    static TEST_KEY: Arc<RotatingKey>;
}

pub(super) fn test_cdn_key() -> Option<Secret> {
    TEST_KEY.try_with(|key| key.next()).ok()
}

async fn with_rotating_key<T>(
    initial: &str,
    late: &str,
    after: usize,
    future: impl Future<Output = T>,
) -> T {
    TEST_KEY
        .scope(
            Arc::new(RotatingKey {
                calls: AtomicUsize::new(0),
                after,
                initial: Secret::new(initial),
                late: Secret::new(late),
            }),
            future,
        )
        .await
}

const INITIAL_KEY: &str = "toy-cdn-key";
const LATE: &str = "late-cdn-source-canary";
const ACTIVE: &str = include_str!("../../tests/fixtures/cdn/webaccelerator-detail.json");
const DISABLED: &str = include_str!("../../tests/fixtures/cdn/webaccelerator-detail-disabled.json");
const DEPLOYING: &str =
    include_str!("../../tests/fixtures/cdn/webaccelerator-detail-deploying.json");
const TOGGLED: &str = include_str!("../../tests/fixtures/cdn/write-toggle.json");
const UPDATED: &str = include_str!("../../tests/fixtures/cdn/write-update.json");
const PURGED: &str = include_str!("../../tests/fixtures/cdn/purge-success.json");
const BUSY_UPDATE: &str = include_str!("../../tests/fixtures/cdn/write-busy-update.json");
const NOT_FOUND: &str = include_str!("../../tests/fixtures/cdn/webaccelerator-not-found.json");

struct PollClock(TestClock);

impl Clock for PollClock {
    fn utc_now(&self) -> time::OffsetDateTime {
        self.0.utc_now()
    }

    fn monotonic_now(&self) -> Instant {
        self.0.monotonic_now()
    }

    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let now = self.0.monotonic_now();
        let delay = deadline.saturating_duration_since(now);
        if delay <= Duration::from_secs(10) {
            self.0.advance(delay);
        }
        self.0.sleep_until(deadline)
    }
}

fn reply(body: &str) -> Response {
    with_status("200 OK", body)
}

fn with_status(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![
            ("Content-Length".into(), body.len().to_string()),
            ("Content-Type".into(), "application/json".into()),
        ],
        body: body.as_bytes().to_vec(),
    }
}

fn cdn_client(server: &Server) -> Client {
    let clock = Arc::new(PollClock(TestClock::new(time::OffsetDateTime::UNIX_EPOCH)));
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_clock(clock)
        .with_static_token(Secret::new("toy-management-token"))
        .with_cdn_api_key(Secret::new(INITIAL_KEY))
        .with_endpoint_overrides(EndpointOverrides {
            cdn: Some(format!("{}/vcdn-api/", server.origin)),
            ..Default::default()
        });
    let config = Config::new(with_product_loopback(Product::Cdn, options, server)).unwrap();
    Client::new(&config)
}

fn data_field(body: &str, name: &str, value: Value) -> String {
    let mut parsed: Value = serde_json::from_str(body).unwrap();
    parsed["data"][name] = value;
    parsed.to_string()
}

fn envelope_field(body: &str, name: &str, value: Value) -> String {
    let mut parsed: Value = serde_json::from_str(body).unwrap();
    parsed[name] = value;
    parsed.to_string()
}

fn check_refusal<T>(result: &Result<T, Failure<T>>, dispatch: WriteDispatch) {
    let Err(failure) = result else {
        panic!("expected source refusal");
    };
    assert_eq!(failure.write_dispatch(), dispatch);
    assert!(failure.error().detail::<RefusedGuard>().is_some());
}

#[tokio::test]
async fn mutations_recheck_preflight_before_dispatch() {
    let active_domain = data_field(ACTIVE, "domainName", json!(LATE));
    let disabled_domain = data_field(DISABLED, "domainName", json!(LATE));
    let active_envelope = envelope_field(ACTIVE, "message", json!(LATE));
    let active_replaced = data_field(ACTIVE, "originHostHeader", json!(LATE));
    let mut observed = Vec::new();
    for (name, preflight, write_reply, follow_up) in [
        ("delete", active_domain.as_str(), TOGGLED, None),
        ("enable", disabled_domain.as_str(), TOGGLED, Some(DEPLOYING)),
        ("disable", active_domain.as_str(), TOGGLED, Some(DISABLED)),
        (
            "update envelope",
            active_envelope.as_str(),
            UPDATED,
            Some(DEPLOYING),
        ),
        (
            "update replaced",
            active_replaced.as_str(),
            UPDATED,
            Some(DEPLOYING),
        ),
    ] {
        let mut responses = vec![reply(preflight), reply(write_reply)];
        if let Some(follow_up) = follow_up {
            responses.push(reply(follow_up));
        }
        let server = Server::start(responses);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let outcome = with_rotating_key(INITIAL_KEY, LATE, 1, async {
            match name {
                "delete" => client
                    .delete_web_accelerator(&ctx, DeleteWebAcceleratorInput::new("cdn-1"))
                    .await
                    .map(drop)
                    .map_err(|failure| {
                        (
                            failure.write_dispatch(),
                            failure.error().detail::<RefusedGuard>().is_some(),
                        )
                    }),
                "enable" => client
                    .enable_web_accelerator(
                        &ctx,
                        EnableWebAcceleratorInput {
                            no_wait: true,
                            ..EnableWebAcceleratorInput::new("cdn-1")
                        },
                    )
                    .await
                    .map(drop)
                    .map_err(|failure| {
                        (
                            failure.write_dispatch(),
                            failure.error().detail::<RefusedGuard>().is_some(),
                        )
                    }),
                "disable" => client
                    .disable_web_accelerator(
                        &ctx,
                        DisableWebAcceleratorInput {
                            no_wait: true,
                            ..DisableWebAcceleratorInput::new("cdn-1")
                        },
                    )
                    .await
                    .map(drop)
                    .map_err(|failure| {
                        (
                            failure.write_dispatch(),
                            failure.error().detail::<RefusedGuard>().is_some(),
                        )
                    }),
                "update envelope" | "update replaced" => client
                    .update_web_accelerator(
                        &ctx,
                        UpdateWebAcceleratorInput {
                            origin_host_header: Some("new.example.test".into()),
                            no_wait: true,
                            ..UpdateWebAcceleratorInput::new("cdn-1")
                        },
                    )
                    .await
                    .map(drop)
                    .map_err(|failure| {
                        (
                            failure.write_dispatch(),
                            failure.error().detail::<RefusedGuard>().is_some(),
                        )
                    }),
                _ => unreachable!(),
            }
        })
        .await;
        observed.push((name, server.requests(), outcome));
    }
    assert_eq!(
        observed,
        [
            "delete",
            "enable",
            "disable",
            "update envelope",
            "update replaced",
        ]
        .map(|name| (name, 1, Err((WriteDispatch::NotSent, true))))
    );

    let server = Server::start(vec![reply(ACTIVE), reply(UPDATED), reply(DEPLOYING)]);
    let client = cdn_client(&server);
    let output = flow_check_scope(
        "cdn update merges preflight under flow check",
        None,
        client.update_web_accelerator(
            &RequestContext::new().0,
            UpdateWebAcceleratorInput {
                origin_host_header: Some("new.example.test".into()),
                no_wait: true,
                ..UpdateWebAcceleratorInput::new("cdn-1")
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 3);
    assert_eq!(output.web_accelerator.status, Field::Value(3));

    let preflight = envelope_field(ACTIVE, "message", json!(LATE));
    let server = Server::start(vec![reply(&preflight), reply(UPDATED), reply(DEPLOYING)]);
    let client = cdn_client(&server);
    let result = with_rotating_key(
        INITIAL_KEY,
        LATE,
        2,
        client.update_web_accelerator(
            &RequestContext::new().0,
            UpdateWebAcceleratorInput {
                origin_host_header: Some("new.example.test".into()),
                no_wait: true,
                ..UpdateWebAcceleratorInput::new("cdn-1")
            },
        ),
    )
    .await;
    assert_eq!(server.requests(), 2);
    check_refusal(&result, WriteDispatch::MayHaveBeenSent);

    let server = Server::start(vec![reply(ACTIVE), reply(BUSY_UPDATE)]);
    let client = cdn_client(&server);
    let failure = client
        .update_web_accelerator(
            &RequestContext::new().0,
            UpdateWebAcceleratorInput {
                origin_host_header: Some("new.example.test".into()),
                no_wait: true,
                ..UpdateWebAcceleratorInput::new("cdn-1")
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert_eq!(
        failure.error().detail::<ErrorDetail>(),
        Some(&ErrorDetail::ResourceBusy)
    );
}

#[tokio::test]
async fn explain_401_rechecks_write_unauthorized_before_detail_read() {
    let unauthorized_late = json!({"message": LATE}).to_string();
    let unauthorized_dirty = json!({"message": INITIAL_KEY}).to_string();
    for (label, body, rotate_at) in [
        ("late", unauthorized_late.as_str(), 2),
        ("dirty", unauthorized_dirty.as_str(), 10),
    ] {
        for operation in ["delete", "enable", "disable", "update"] {
            let preflight = if operation == "enable" {
                DISABLED
            } else {
                ACTIVE
            };
            let server = Server::start(vec![
                reply(preflight),
                with_status("401 Unauthorized", body),
                with_status("404 Not Found", ""),
            ]);
            let client = cdn_client(&server);
            let ctx = RequestContext::new().0;
            let (class, dispatch) = with_rotating_key(INITIAL_KEY, LATE, rotate_at, async {
                match operation {
                    "delete" => {
                        let failure = client
                            .delete_web_accelerator(&ctx, DeleteWebAcceleratorInput::new("cdn-1"))
                            .await
                            .unwrap_err();
                        (failure.error().class(), failure.write_dispatch())
                    }
                    "enable" => {
                        let failure = client
                            .enable_web_accelerator(&ctx, EnableWebAcceleratorInput::new("cdn-1"))
                            .await
                            .unwrap_err();
                        (failure.error().class(), failure.write_dispatch())
                    }
                    "disable" => {
                        let failure = client
                            .disable_web_accelerator(&ctx, DisableWebAcceleratorInput::new("cdn-1"))
                            .await
                            .unwrap_err();
                        (failure.error().class(), failure.write_dispatch())
                    }
                    "update" => {
                        let failure = client
                            .update_web_accelerator(
                                &ctx,
                                UpdateWebAcceleratorInput {
                                    origin_host_header: Some("new.example.test".into()),
                                    no_wait: true,
                                    ..UpdateWebAcceleratorInput::new("cdn-1")
                                },
                            )
                            .await
                            .unwrap_err();
                        (failure.error().class(), failure.write_dispatch())
                    }
                    _ => unreachable!(),
                }
            })
            .await;
            assert_eq!(server.requests(), 2, "{label} {operation}");
            assert_eq!(class, ErrorClass::Auth, "{label} {operation}");
            assert_eq!(
                dispatch,
                WriteDispatch::MayHaveBeenSent,
                "{label} {operation}"
            );
        }
    }
}

#[tokio::test]
async fn toggle_confirmation_rechecks_continuation_and_retires_superseded_polls() {
    for enable in [true, false] {
        let initial = if enable { DISABLED } else { ACTIVE };
        let settled = if enable { ACTIVE } else { DISABLED };
        let unchanged_late = data_field(initial, "domainName", json!(LATE));

        let server = Server::start(vec![
            reply(initial),
            reply(TOGGLED),
            reply(&unchanged_late),
            reply(settled),
        ]);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let (dispatch, detail, refused) = with_rotating_key(INITIAL_KEY, LATE, 3, async {
            if enable {
                let failure = client
                    .enable_web_accelerator(
                        &ctx,
                        EnableWebAcceleratorInput {
                            no_wait: true,
                            ..EnableWebAcceleratorInput::new("cdn-1")
                        },
                    )
                    .await
                    .unwrap_err();
                (
                    failure.write_dispatch(),
                    failure.error().detail::<ErrorDetail>().copied(),
                    failure.error().detail::<RefusedGuard>().is_some(),
                )
            } else {
                let failure = client
                    .disable_web_accelerator(
                        &ctx,
                        DisableWebAcceleratorInput {
                            no_wait: true,
                            ..DisableWebAcceleratorInput::new("cdn-1")
                        },
                    )
                    .await
                    .unwrap_err();
                (
                    failure.write_dispatch(),
                    failure.error().detail::<ErrorDetail>().copied(),
                    failure.error().detail::<RefusedGuard>().is_some(),
                )
            }
        })
        .await;
        assert_eq!(server.requests(), 3);
        assert_eq!(dispatch, WriteDispatch::MayHaveBeenSent);
        assert_eq!(detail, Some(ErrorDetail::StatusUnconfirmed));
        assert!(refused);

        let server = Server::start(vec![
            reply(initial),
            reply(TOGGLED),
            reply(&unchanged_late),
            reply(initial),
            reply(settled),
        ]);
        let client = cdn_client(&server);
        let changed = with_rotating_key(INITIAL_KEY, LATE, 4, async {
            if enable {
                client
                    .enable_web_accelerator(
                        &ctx,
                        EnableWebAcceleratorInput {
                            no_wait: true,
                            ..EnableWebAcceleratorInput::new("cdn-1")
                        },
                    )
                    .await
                    .unwrap()
                    .changed
            } else {
                client
                    .disable_web_accelerator(
                        &ctx,
                        DisableWebAcceleratorInput {
                            no_wait: true,
                            ..DisableWebAcceleratorInput::new("cdn-1")
                        },
                    )
                    .await
                    .unwrap()
                    .changed
            }
        })
        .await;
        assert!(changed);
        assert_eq!(server.requests(), 5);
    }
}

#[tokio::test]
async fn settlement_rechecks_continuation_and_retires_superseded_polls() {
    let deploying_late = data_field(DEPLOYING, "domainName", json!(LATE));
    let ctx = RequestContext::new().0;

    let server = Server::start(vec![
        reply(DISABLED),
        reply(TOGGLED),
        reply(&deploying_late),
        reply(ACTIVE),
    ]);
    let client = cdn_client(&server);
    let result = with_rotating_key(
        INITIAL_KEY,
        LATE,
        3,
        client.enable_web_accelerator(&ctx, EnableWebAcceleratorInput::new("cdn-1")),
    )
    .await;
    assert_eq!(server.requests(), 3);
    check_refusal(&result, WriteDispatch::MayHaveBeenSent);
    assert_eq!(result.unwrap_err().error().class(), ErrorClass::NotSettled);

    let server = Server::start(vec![
        reply(ACTIVE),
        reply(UPDATED),
        reply(&deploying_late),
        reply(ACTIVE),
    ]);
    let client = cdn_client(&server);
    let result = with_rotating_key(
        INITIAL_KEY,
        LATE,
        3,
        client.update_web_accelerator(
            &ctx,
            UpdateWebAcceleratorInput {
                origin_host_header: Some("new.example.test".into()),
                ..UpdateWebAcceleratorInput::new("cdn-1")
            },
        ),
    )
    .await;
    assert_eq!(server.requests(), 3);
    check_refusal(&result, WriteDispatch::MayHaveBeenSent);
    assert_eq!(result.unwrap_err().error().class(), ErrorClass::NotSettled);

    let server = Server::start(vec![
        reply(ACTIVE),
        reply(UPDATED),
        reply(&deploying_late),
        reply(DEPLOYING),
        reply(ACTIVE),
    ]);
    let client = cdn_client(&server);
    let output = with_rotating_key(
        INITIAL_KEY,
        LATE,
        4,
        client.update_web_accelerator(
            &ctx,
            UpdateWebAcceleratorInput {
                origin_host_header: Some("new.example.test".into()),
                ..UpdateWebAcceleratorInput::new("cdn-1")
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 5);
    assert_eq!(output.web_accelerator.status, Field::Value(1));
}

#[tokio::test]
async fn empty_declared_requests_ignore_unrelated_dirty_receipts() {
    let ctx = RequestContext::new().0;

    let server = Server::start(vec![reply(PURGED)]);
    let client = cdn_client(&server);
    let body =
        Bytes::from_static(br#"{"cdnDomain":"cdn.example.test","patterns":["/a"],"type":"URI"}"#);
    let result =
        crate::wire::product::exit::scope(with_rotating_key(INITIAL_KEY, LATE, 0, async {
            let mut evidence = Evidence::for_write();
            let _unrelated = evidence
                .retain_test_receipt("cdn.unrelated", LATE.as_bytes())
                .unwrap();
            client
                .call_with_evidence(
                    &ctx,
                    &writes::PURGE,
                    &[],
                    body,
                    &SourceSet::default(),
                    &mut evidence,
                )
                .await
        }))
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 1);

    let server = Server::start(vec![
        reply(&data_field(DISABLED, "domainName", json!(LATE))),
        reply(TOGGLED),
        reply(DEPLOYING),
    ]);
    let client = cdn_client(&server);
    let output = with_rotating_key(
        INITIAL_KEY,
        LATE,
        2,
        client.enable_web_accelerator(
            &ctx,
            EnableWebAcceleratorInput {
                no_wait: true,
                ..EnableWebAcceleratorInput::new("cdn-1")
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 3);
    assert!(output.changed);

    let server = Server::start(vec![reply(ACTIVE)]);
    let client = cdn_client(&server);
    let result =
        crate::wire::product::exit::scope(with_rotating_key(INITIAL_KEY, LATE, 0, async {
            let mut evidence = Evidence::new();
            let _unrelated = evidence
                .retain_test_receipt("cdn.unrelated", LATE.as_bytes())
                .unwrap();
            client
                .call_with_evidence(
                    &ctx,
                    &reads::GET_WEB,
                    &["cdn-1"],
                    Bytes::new(),
                    &SourceSet::default(),
                    &mut evidence,
                )
                .await
        }))
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn settlement_classifies_only_clean_detail_absence_as_not_found() {
    let reflected_envelope = envelope_field(NOT_FOUND, "message", json!(INITIAL_KEY));
    let reflected_404 = json!({"message": INITIAL_KEY}).to_string();
    let cases = [
        ("envelope clean", reply(NOT_FOUND), ErrorClass::NotFound),
        (
            "envelope reflected",
            reply(&reflected_envelope),
            ErrorClass::NotSettled,
        ),
        (
            "http 404 clean",
            with_status("404 Not Found", ""),
            ErrorClass::NotFound,
        ),
        (
            "http 404 reflected",
            with_status("404 Not Found", &reflected_404),
            ErrorClass::NotSettled,
        ),
    ];
    for (label, response, expected) in cases {
        let server = Server::start(vec![
            reply(ACTIVE),
            reply(UPDATED),
            reply(DEPLOYING),
            response,
        ]);
        let client = cdn_client(&server);
        let failure = client
            .update_web_accelerator(
                &RequestContext::new().0,
                UpdateWebAcceleratorInput {
                    origin_host_header: Some("new.example.test".into()),
                    ..UpdateWebAcceleratorInput::new("cdn-1")
                },
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 4, "{label}");
        assert_eq!(
            failure.write_dispatch(),
            WriteDispatch::MayHaveBeenSent,
            "{label}"
        );
        assert_eq!(failure.error().class(), expected, "{label}");
    }
}
