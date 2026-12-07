use super::*;
use crate::{Clock, TestClock};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::time::Instant;

const LATE: &str = "late-dns-source-canary";
const CREATED_ZONE: &str = include_str!("../../../../tests/fixtures/dns/create_hosted_zone.json");
const CREATED_RECORD: &str = include_str!("../../../../tests/fixtures/dns/create_record.json");

struct PollClock(TestClock);

impl Clock for PollClock {
    fn utc_now(&self) -> time::OffsetDateTime {
        self.0.utc_now()
    }

    fn monotonic_now(&self) -> Instant {
        self.0.monotonic_now()
    }

    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let interval = Duration::from_secs(2);
        if deadline == self.monotonic_now() + interval {
            self.0.advance(interval);
        }
        self.0.sleep_until(deadline)
    }
}

pub(super) fn rotating_client(
    server: &Server,
    bearer: &'static str,
    after: usize,
    clock: std::sync::Arc<dyn crate::Clock>,
) -> Client {
    use crate::{CredentialsProvider, Token};
    use std::future::ready;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Provider {
        calls: AtomicUsize,
        confirmation_bearer: &'static str,
        after: usize,
    }
    impl CredentialsProvider for Provider {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
            let value = if self.calls.fetch_add(1, Ordering::Relaxed) < self.after {
                BEARER
            } else {
                self.confirmation_bearer
            };
            Box::pin(ready(Ok(Token::new(Secret::new(value), None))))
        }
        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(ready(Ok(())))
        }
    }
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_clock(clock)
            .with_credentials_provider(Arc::new(Provider {
                calls: AtomicUsize::new(0),
                confirmation_bearer: bearer,
                after,
            }))
            .with_endpoint_overrides(EndpointOverrides {
                dns: Some(format!("{}/vdns-api/", server.origin)),
                ..Default::default()
            }),
    )
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    Client::new(&config)
}

fn rotating(server: &Server, after: usize) -> Client {
    rotating_client(
        server,
        LATE,
        after,
        Arc::new(PollClock(TestClock::new(time::OffsetDateTime::UNIX_EPOCH))),
    )
}

fn field(body: &str, name: &str, value: &str) -> String {
    let mut body: Value = serde_json::from_str(body).unwrap();
    body["data"][name] = json!(value);
    body.to_string()
}

fn check_refusal<T>(result: &Result<T, Failure<T>>, dispatch: WriteDispatch) {
    let Err(failure) = result else {
        panic!("expected source refusal");
    };
    assert_eq!(failure.write_dispatch(), dispatch);
    assert!(
        failure
            .error()
            .detail::<operation::RefusedGuard>()
            .is_some()
    );
}

#[tokio::test]
async fn mutations_recheck_each_ready_zone_before_dispatch() {
    let ready = field(&field(ZONE, "description", "before"), "domainName", LATE);
    let mut observed = Vec::new();
    for operation in [
        "create record",
        "update zone",
        "update record",
        "delete zone",
        "delete record",
    ] {
        let write_reply = if operation == "create record" {
            response("200 OK", CREATED_RECORD)
        } else {
            response("204 No Content", "")
        };
        let server = Server::start(vec![
            response("200 OK", &ready),
            write_reply,
            response("200 OK", &field(ZONE, "description", "new")),
        ]);
        let client = rotating(&server, 1);
        let ctx = RequestContext::new().0;
        let refused = match operation {
            "create record" => client
                .create_record(
                    &ctx,
                    CreateRecordInput {
                        no_wait: true,
                        ..CreateRecordInput::new("zone-1", "A", vec![])
                    },
                )
                .await
                .map(drop)
                .map_err(|failure| failure.into_parts().2),
            "update zone" => client
                .update_hosted_zone(
                    &ctx,
                    UpdateHostedZoneInput {
                        description: Some("new".into()),
                        no_wait: true,
                        ..UpdateHostedZoneInput::new("zone-1")
                    },
                )
                .await
                .map(drop)
                .map_err(|failure| failure.into_parts().2),
            "update record" => client
                .update_record(
                    &ctx,
                    UpdateRecordInput {
                        ttl: Some(301),
                        no_wait: true,
                        ..UpdateRecordInput::new("zone-1", "record-1")
                    },
                )
                .await
                .map(drop)
                .map_err(|failure| failure.into_parts().2),
            "delete zone" => client
                .delete_hosted_zone(
                    &ctx,
                    DeleteHostedZoneInput {
                        no_wait: true,
                        ..DeleteHostedZoneInput::new("zone-1")
                    },
                )
                .await
                .map(drop)
                .map_err(|failure| failure.into_parts().2),
            "delete record" => client
                .delete_record(
                    &ctx,
                    DeleteRecordInput {
                        no_wait: true,
                        ..DeleteRecordInput::new("zone-1", "record-1")
                    },
                )
                .await
                .map(drop)
                .map_err(|failure| failure.into_parts().2),
            _ => unreachable!(),
        };
        observed.push((operation, server.requests(), refused));
    }
    assert_eq!(
        observed,
        [
            "create record",
            "update zone",
            "update record",
            "delete zone",
            "delete record"
        ]
        .map(|operation| (operation, 1, Err(WriteDispatch::NotSent)))
    );
}

#[tokio::test]
async fn readiness_poll_rechecks_the_response_that_allowed_another_read() {
    let busy = field(&field(ZONE, "status", "CREATING"), "description", LATE);
    let server = Server::start(vec![
        response("200 OK", &busy),
        response("200 OK", ZONE),
        response("204 No Content", ""),
    ]);
    let result = rotating(&server, 1)
        .delete_hosted_zone(
            &RequestContext::new().0,
            DeleteHostedZoneInput {
                no_wait: true,
                ..DeleteHostedZoneInput::new("zone-1")
            },
        )
        .await;
    assert_eq!(server.requests(), 1);
    check_refusal(&result, WriteDispatch::NotSent);
}

#[tokio::test]
async fn zone_create_confirmation_rechecks_the_acknowledgement() {
    let server = Server::start(vec![
        response("200 OK", &field(CREATED_ZONE, "description", LATE)),
        response("200 OK", ZONE),
    ]);
    let result = rotating(&server, 1)
        .create_hosted_zone(
            &RequestContext::new().0,
            CreateHostedZoneInput::new("example.test", vec![]),
        )
        .await;
    assert_eq!(server.requests(), 1);
    check_refusal(&result, WriteDispatch::MayHaveBeenSent);
    assert!(result.unwrap_err().partial().is_none());
}

#[tokio::test]
async fn record_create_confirmation_rechecks_the_acknowledgement_on_both_reads() {
    for sent in [2, 3] {
        let server = Server::start(vec![
            response("200 OK", ZONE),
            response("200 OK", &field(CREATED_RECORD, "subDomain", LATE)),
            response("200 OK", ZONE),
            response("200 OK", RECORD),
        ]);
        let result = rotating(&server, sent)
            .create_record(
                &RequestContext::new().0,
                CreateRecordInput::new("zone-1", "A", vec![]),
            )
            .await;
        assert_eq!(server.requests(), sent);
        check_refusal(&result, WriteDispatch::MayHaveBeenSent);
    }
}

#[tokio::test]
async fn zone_settlement_rechecks_its_continuation() {
    let pending = field(&field(ZONE, "status", "CREATING"), "description", LATE);
    let server = Server::start(vec![
        response("200 OK", CREATED_ZONE),
        response("200 OK", &pending),
        response("200 OK", ZONE),
    ]);
    let result = rotating(&server, 2)
        .create_hosted_zone(
            &RequestContext::new().0,
            CreateHostedZoneInput::new("example.test", vec![]),
        )
        .await;
    assert_eq!(server.requests(), 2);
    check_refusal(&result, WriteDispatch::MayHaveBeenSent);
}

#[tokio::test]
async fn record_update_confirmation_rechecks_the_zone_before_reading_the_record() {
    let server = Server::start(vec![
        response("200 OK", ZONE),
        response("204 No Content", ""),
        response("200 OK", &field(ZONE, "description", LATE)),
        response("200 OK", RECORD),
    ]);
    let result = rotating(&server, 3)
        .update_record(
            &RequestContext::new().0,
            UpdateRecordInput {
                ttl: Some(300),
                ..UpdateRecordInput::new("zone-1", "record-1")
            },
        )
        .await;
    assert_eq!(server.requests(), 3);
    check_refusal(&result, WriteDispatch::MayHaveBeenSent);
}

#[tokio::test]
async fn record_settlement_rechecks_both_continuation_responses() {
    for dirty_zone in [true, false] {
        let zone = if dirty_zone {
            field(ZONE, "description", LATE)
        } else {
            ZONE.into()
        };
        let record = if dirty_zone {
            RECORD.into()
        } else {
            field(RECORD, "subDomain", LATE)
        };
        for sent in [4, 5] {
            let server = Server::start(vec![
                response("200 OK", ZONE),
                response("204 No Content", ""),
                response("200 OK", &zone),
                response("200 OK", &record),
                response("200 OK", ZONE),
                response("200 OK", RECORD),
            ]);
            let result = rotating(&server, sent)
                .update_record(
                    &RequestContext::new().0,
                    UpdateRecordInput {
                        ttl: Some(300),
                        ..UpdateRecordInput::new("zone-1", "record-1")
                    },
                )
                .await;
            assert_eq!(server.requests(), sent);
            check_refusal(&result, WriteDispatch::MayHaveBeenSent);
        }
    }
}

#[tokio::test]
async fn record_update_retains_qualifying_poll_proofs_across_updating_polls() {
    let updating_zone = field(ZONE, "status", "UPDATING");
    for dirty_zone in [true, false] {
        let first_zone = if dirty_zone {
            field(ZONE, "description", LATE)
        } else {
            ZONE.into()
        };
        let first_record = if dirty_zone {
            RECORD.into()
        } else {
            field(RECORD, "subDomain", LATE)
        };
        let server = Server::start(vec![
            response("200 OK", ZONE),
            response("204 No Content", ""),
            response("200 OK", &first_zone),
            response("200 OK", &first_record),
            response("200 OK", &updating_zone),
            response("200 OK", RECORD),
            response("200 OK", ZONE),
            response("200 OK", RECORD),
        ]);
        let result = rotating(&server, 6)
            .update_record(
                &RequestContext::new().0,
                UpdateRecordInput {
                    ttl: Some(300),
                    ..UpdateRecordInput::new("zone-1", "record-1")
                },
            )
            .await;
        assert_eq!(server.requests(), 8);
        check_refusal(&result, WriteDispatch::MayHaveBeenSent);
    }
}

#[tokio::test]
async fn record_update_retires_superseded_qualifying_poll_proofs() {
    let old_ttl = RECORD.replace("300", "299");
    for dirty_zone in [true, false] {
        let first_zone = if dirty_zone {
            field(ZONE, "description", LATE)
        } else {
            ZONE.into()
        };
        let first_record = if dirty_zone {
            old_ttl.clone()
        } else {
            field(&old_ttl, "subDomain", LATE)
        };
        let server = Server::start(vec![
            response("200 OK", ZONE),
            response("204 No Content", ""),
            response("200 OK", &first_zone),
            response("200 OK", &first_record),
            response("200 OK", ZONE),
            response("200 OK", &old_ttl),
            response("200 OK", ZONE),
            response("200 OK", RECORD),
        ]);
        let output = rotating(&server, 6)
            .update_record(
                &RequestContext::new().0,
                UpdateRecordInput {
                    ttl: Some(300),
                    ..UpdateRecordInput::new("zone-1", "record-1")
                },
            )
            .await
            .unwrap();
        assert_eq!(server.requests(), 8);
        assert_eq!(output.record.ttl, Field::Value(300));
    }
}

#[tokio::test]
async fn delete_confirmation_stops_on_truncated_response() {
    let server = Server::start(vec![
        response("200 OK", ZONE),
        response("204 No Content", ""),
        Response::RawClose(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
    ]);
    let failure = rotating(&server, usize::MAX)
        .delete_hosted_zone(
            &RequestContext::new().0,
            DeleteHostedZoneInput::new("zone-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.error().receipt_refused());
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}

#[tokio::test]
async fn delete_confirmation_rechecks_the_response_that_allowed_another_probe() {
    let ctx = RequestContext::new().0;
    let zone = Server::start(vec![
        response("200 OK", ZONE),
        response("204 No Content", ""),
        response("200 OK", &field(ZONE, "description", LATE)),
        response("404 Not Found", ""),
    ]);
    let result = rotating(&zone, 3)
        .delete_hosted_zone(&ctx, DeleteHostedZoneInput::new("zone-1"))
        .await;
    assert_eq!(zone.requests(), 3);
    check_refusal(&result, WriteDispatch::MayHaveBeenSent);

    let record = Server::start(vec![
        response("200 OK", ZONE),
        response("204 No Content", ""),
        response("200 OK", &field(RECORD, "subDomain", LATE)),
        response("404 Not Found", ""),
    ]);
    let result = rotating(&record, 3)
        .delete_record(&ctx, DeleteRecordInput::new("zone-1", "record-1"))
        .await;
    assert_eq!(record.requests(), 3);
    check_refusal(&result, WriteDispatch::MayHaveBeenSent);
}

#[tokio::test]
async fn one_shot_record_confirmation_is_independent_of_preflight_readiness() {
    let server = Server::start(vec![
        response("200 OK", &field(ZONE, "description", LATE)),
        response("204 No Content", ""),
        response("200 OK", RECORD),
    ]);
    let output = rotating(&server, 2)
        .update_record(
            &RequestContext::new().0,
            UpdateRecordInput {
                ttl: Some(300),
                no_wait: true,
                ..UpdateRecordInput::new("zone-1", "record-1")
            },
        )
        .await
        .unwrap();
    assert_eq!(output.record.id, "record-1");
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn zone_replacement_settlement_rechecks_the_snapshot_for_inherited_fields() {
    for first_poll_matches in [true, false] {
        let current = field(&field(ZONE, "description", "before"), "domainName", LATE);
        let matching = field(ZONE, "description", "new");
        let pending = field(ZONE, "description", "before");
        let server = Server::start(vec![
            response("200 OK", &current),
            response("204 No Content", ""),
            response(
                "200 OK",
                if first_poll_matches {
                    &matching
                } else {
                    &pending
                },
            ),
            response("200 OK", &matching),
        ]);
        let after = if first_poll_matches { 2 } else { 3 };
        let result = rotating(&server, after)
            .update_hosted_zone(
                &RequestContext::new().0,
                UpdateHostedZoneInput {
                    description: Some("new".into()),
                    ..UpdateHostedZoneInput::new("zone-1")
                },
            )
            .await;
        assert_eq!(server.requests(), 3);
        check_refusal(&result, WriteDispatch::MayHaveBeenSent);
    }
}

#[tokio::test]
async fn zone_replacement_error_status_is_classified_before_checking_inherited_snapshot() {
    let current = field(&field(ZONE, "description", "before"), "domainName", LATE);
    let failed = field(&field(ZONE, "status", "ERROR"), "description", "before");
    let server = Server::start(vec![
        response("200 OK", &current),
        response("204 No Content", ""),
        response("200 OK", &failed),
    ]);
    let failure = rotating(&server, 2)
        .update_hosted_zone(
            &RequestContext::new().0,
            UpdateHostedZoneInput {
                description: Some("new".into()),
                ..UpdateHostedZoneInput::new("zone-1")
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::Failed);
    assert_eq!(failure.partial().unwrap().hosted_zone.status, "ERROR");
}
