mod delete_fixture;
use delete_fixture::{assert_delete_requests, delete_client, delete_server};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};

use super::*;
use crate::wire::product::{evidence::Evidence, exit, guard::Guarded};
use crate::{CredentialsProvider, ErrorClass, List, Token, WriteDispatch};

const EARLY: &str = "synthetic-early-volume-write";
const LATE: &str = "synthetic-late-volume-write";
const ORDINARY: &str = "unused-volume-write-field";
const ACCEPTED: &str = "202 Accepted";

struct Sequence {
    tokens: Vec<&'static str>,
    next: AtomicUsize,
}

impl Sequence {
    fn new(tokens: Vec<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            tokens,
            next: AtomicUsize::new(0),
        })
    }
}

impl CredentialsProvider for Sequence {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            let index = self.next.fetch_add(1, Ordering::SeqCst);
            let value = self
                .tokens
                .get(index)
                .or_else(|| self.tokens.last())
                .copied()
                .unwrap_or(EARLY);
            Ok(Token::new(Secret::new(value), None))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn sequenced_client(server: &Server, tokens: Vec<&'static str>) -> Client {
    let clock = crate::testing::clock_advancing_on_sleep(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        Duration::from_secs(2),
    );
    configured_client(
        server,
        "hcm-3",
        ConfigOptions::default()
            .with_clock(Arc::new(clock))
            .with_credentials_provider(Sequence::new(tokens)),
    )
}

async fn flow<T>(name: &'static str, operation: impl Future<Output = T>) -> T {
    exit::flow::fixture_scope(name, &[], None, operation).await
}

fn http(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn reply(body: Value) -> Response {
    response(&body.to_string())
}

fn volume_body(status: &str, size: u64, server_id: Option<&str>, extra: &str) -> Response {
    let servers: Vec<&str> = server_id.into_iter().collect();
    reply(json!({
        "data": {
            "uuid": "volume-1",
            "name": "toy-volume",
            "size": size,
            "status": status,
            "volumeTypeId": "type-1",
            "serverId": server_id,
            "serverIdList": servers,
            "ignored": extra,
        }
    }))
}

fn server_body(status: &str, extra: &str) -> Response {
    reply(json!({
        "data": {
            "status": status,
            "bootVolumeId": "boot-1",
            "ignored": extra,
        }
    }))
}

fn dirty_evidence() -> (Evidence, Guarded<()>) {
    let dirty = format!(r#"{{"ignored":"{LATE}"}}"#);
    let evidence = Evidence::new();
    let held = evidence
        .retain_test_receipt("test.unrelated", dirty.as_bytes())
        .unwrap();
    (evidence, held)
}

#[tokio::test]
async fn unrelated_dirty_receipt_does_not_block_empty_volume_reads() {
    let server = Server::start(vec![
        response(r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#),
        volume_body("AVAILABLE", 1, None, ORDINARY),
        response("[]"),
        response(r#"{"volumeTypeZones":[]}"#),
        response(r#"{"volumeTypes":[{"id":"type-1"}]}"#),
        response(r#"{"optimumPrice":3200}"#),
    ]);
    let client = sequenced_client(&server, vec![LATE; 6]);
    let (ctx, _) = RequestContext::new();
    exit::scope(async {
        let (mut evidence, _held) = dirty_evidence();
        assert!(
            client
                .volumes(&ctx, &ListVolumesInput::default(), &mut evidence)
                .await
                .is_ok()
        );

        let (mut evidence, _held) = dirty_evidence();
        assert!(
            client
                .get_volume_with_evidence(&ctx, "volume-1", &mut evidence)
                .await
                .is_ok()
        );

        let (mut evidence, _held) = dirty_evidence();
        assert!(
            client
                .list_volumes_by_server_with_evidence(&ctx, "server-1", &mut evidence)
                .await
                .is_ok()
        );

        let (mut evidence, _held) = dirty_evidence();
        let read = Read::vserver(
            "volume.ListVolumeTypeZones",
            "v1/{}/volume_type_zones",
            wire::SNAPSHOT_SHAPE,
        );
        let zones: ListVolumeTypeZonesOutput = client
            .read(
                &ctx,
                read,
                &["project-1"],
                &[],
                &mut evidence,
                |raw, names| {
                    Ok(List {
                        items: wire::Object::parse(raw, names)?.value("volumeTypeZones")?,
                    })
                },
            )
            .await
            .unwrap();
        assert!(zones.items.is_empty());

        let (mut evidence, _held) = dirty_evidence();
        let read = Read::vserver(
            "volume.GetVolumeType",
            "v1/{}/volume_types/{}",
            wire::SNAPSHOT_SHAPE,
        );
        let rows: Vec<VolumeType> = client
            .read_value(
                &ctx,
                read,
                &["project-1", "independent-type"],
                &[],
                &mut evidence,
                |raw, names| wire::Object::parse(raw, names)?.value("volumeTypes"),
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);

        let (mut evidence, _held) = dirty_evidence();
        let quote = super::quotes::create_quote(
            "volume.QuoteCreateVolume",
            &CreateVolumeInput {
                zone_id: "zone-independent".into(),
                volume_type_id: "type-independent".into(),
                size: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let empty = crate::wire::product::guard::SourceSet::default();
        let quoted = client
            .request_volume_quote_using(&ctx, quote, &mut evidence, &empty)
            .await
            .unwrap();
        assert_eq!(quoted.optimum_price, 3200.0);
    })
    .await;
    assert_eq!(server.requests(), 6);
}

#[tokio::test]
async fn detach_preflight_server_read_rechecks_volume_source() {
    for (rotate_at_server, expected_requests) in [(true, 1), (false, 3)] {
        let server = Server::start(vec![
            volume_body("IN-USE", 1, Some("server-1"), LATE),
            server_body("STOPPED", ORDINARY),
            http(ACCEPTED, ""),
        ]);
        let tokens = if rotate_at_server {
            vec![EARLY, LATE, LATE]
        } else {
            vec![EARLY, EARLY, EARLY]
        };
        let client = sequenced_client(&server, tokens);
        let (ctx, _) = RequestContext::new();
        let result = flow(
            "detach_preflight_server_read_rechecks_volume_source",
            client.detach_volume(
                &ctx,
                DetachVolumeInput {
                    volume_id: "volume-1".into(),
                    server_id: "server-1".into(),
                    allow_running: false,
                    no_wait: true,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        if rotate_at_server {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(failure.error().has_identity(ErrorClass::InvalidInput));
            assert!(!format!("{failure:?}").contains(LATE));
        } else {
            assert!(result.unwrap().changed);
        }
    }
}

#[tokio::test]
async fn attach_volume_write_and_settlement_recheck_sources() {
    let input = |no_wait| AttachVolumeInput {
        volume_id: "volume-1".into(),
        server_id: "server-1".into(),
        no_wait,
    };
    let (ctx, _) = RequestContext::new();

    for (rotated, expected_requests) in [(true, 1), (false, 2)] {
        let server = Server::start(vec![
            volume_body("AVAILABLE", 1, None, LATE),
            http(ACCEPTED, ""),
        ]);
        let tokens = if rotated {
            vec![EARLY, LATE]
        } else {
            vec![EARLY, EARLY]
        };
        let result = flow(
            "attach_write_source",
            sequenced_client(&server, tokens).attach_volume(&ctx, input(true)),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        if rotated {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(failure.error().has_identity(ErrorClass::InvalidInput));
        } else {
            assert!(result.unwrap().changed);
        }
    }

    let server = Server::start(vec![
        volume_body("AVAILABLE", 1, None, LATE),
        http(ACCEPTED, ""),
        volume_body("IN-USE", 1, Some("server-1"), ORDINARY),
    ]);
    let failure = flow(
        "attach_poll1_rechecks_preflight",
        sequenced_client(&server, vec![EARLY, EARLY, LATE]).attach_volume(&ctx, input(false)),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);

    let server = Server::start(vec![
        volume_body("AVAILABLE", 1, None, ORDINARY),
        http(ACCEPTED, ""),
        volume_body("AVAILABLE", 1, None, LATE),
        volume_body("IN-USE", 1, Some("server-1"), ORDINARY),
    ]);
    let failure = flow(
        "attach_poll2_rechecks_poll1",
        sequenced_client(&server, vec![EARLY, EARLY, EARLY, LATE])
            .attach_volume(&ctx, input(false)),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);

    let server = Server::start(vec![
        volume_body("AVAILABLE", 1, None, LATE),
        http(ACCEPTED, ""),
        volume_body("AVAILABLE", 1, None, ORDINARY),
        volume_body("IN-USE", 1, Some("server-1"), ORDINARY),
    ]);
    let out = flow(
        "attach_poll2_retires_preflight",
        sequenced_client(&server, vec![EARLY, EARLY, EARLY, LATE])
            .attach_volume(&ctx, input(false)),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 4);
    assert_eq!(out.volume.status, "IN-USE");
}

#[tokio::test]
async fn detach_volume_write_and_settlement_recheck_both_preflights_and_continuation() {
    let input = |no_wait| DetachVolumeInput {
        volume_id: "volume-1".into(),
        server_id: "server-1".into(),
        allow_running: false,
        no_wait,
    };
    let (ctx, _) = RequestContext::new();

    for (volume_extra, server_extra, tokens, expected_requests, expect_ok) in [
        (LATE, ORDINARY, vec![EARLY, EARLY, LATE], 2, false),
        (ORDINARY, LATE, vec![EARLY, EARLY, LATE], 2, false),
        (ORDINARY, ORDINARY, vec![EARLY, EARLY, EARLY], 3, true),
    ] {
        let server = Server::start(vec![
            volume_body("IN-USE", 1, Some("server-1"), volume_extra),
            server_body("STOPPED", server_extra),
            http(ACCEPTED, ""),
        ]);
        let result = flow(
            "detach_write_sources",
            sequenced_client(&server, tokens).detach_volume(&ctx, input(true)),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        if expect_ok {
            assert!(result.unwrap().changed);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(failure.error().has_identity(ErrorClass::InvalidInput));
        }
    }

    for (volume_extra, server_extra) in [(LATE, ORDINARY), (ORDINARY, LATE)] {
        let server = Server::start(vec![
            volume_body("IN-USE", 1, Some("server-1"), volume_extra),
            server_body("STOPPED", server_extra),
            http(ACCEPTED, ""),
            volume_body("AVAILABLE", 1, None, ORDINARY),
        ]);
        let failure = flow(
            "detach_poll1_rechecks_preflights",
            sequenced_client(&server, vec![EARLY, EARLY, EARLY, LATE])
                .detach_volume(&ctx, input(false)),
        )
        .await
        .unwrap_err();
        assert_eq!(server.requests(), 3);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    }

    let server = Server::start(vec![
        volume_body("IN-USE", 1, Some("server-1"), ORDINARY),
        server_body("STOPPED", ORDINARY),
        http(ACCEPTED, ""),
        volume_body("IN-USE", 1, Some("server-1"), LATE),
        volume_body("AVAILABLE", 1, None, ORDINARY),
    ]);
    let failure = flow(
        "detach_poll2_rechecks_poll1",
        sequenced_client(&server, vec![EARLY, EARLY, EARLY, EARLY, LATE])
            .detach_volume(&ctx, input(false)),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 4);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);

    let server = Server::start(vec![
        volume_body("IN-USE", 1, Some("server-1"), LATE),
        server_body("STOPPED", LATE),
        http(ACCEPTED, ""),
        volume_body("IN-USE", 1, Some("server-1"), ORDINARY),
        volume_body("AVAILABLE", 1, None, ORDINARY),
    ]);
    let out = flow(
        "detach_poll2_retires_preflights",
        sequenced_client(&server, vec![EARLY, EARLY, EARLY, EARLY, LATE])
            .detach_volume(&ctx, input(false)),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 5);
    assert_eq!(out.volume.status, "AVAILABLE");
}

#[tokio::test]
async fn delete_volume_write_and_settlement_recheck_preflight_and_continuation() {
    let input = |no_wait| DeleteVolumeInput {
        volume_id: "volume-1".into(),
        no_wait,
    };
    let (ctx, _) = RequestContext::new();

    for (rotated, expected_requests) in [(true, 3), (false, 6)] {
        let server = delete_server(vec![
            volume_body("AVAILABLE", 1, None, LATE),
            http(ACCEPTED, ""),
        ]);
        let tokens = if rotated {
            vec![EARLY, EARLY, EARLY, LATE]
        } else {
            vec![EARLY; 6]
        };
        let result = flow(
            "delete_write_source",
            delete_client(&server, tokens).delete_volume(&ctx, input(true)),
        )
        .await;
        assert_delete_requests(&server, expected_requests);
        if rotated {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(
                failure
                    .error()
                    .detail::<crate::wire::product::operation::RefusedGuard>()
                    .is_some()
            );
        } else {
            assert!(result.is_ok());
        }
    }

    let server = delete_server(vec![
        volume_body("AVAILABLE", 1, None, LATE),
        http(ACCEPTED, ""),
        http("404 Not Found", "{}"),
    ]);
    let failure = flow(
        "delete_poll1_rechecks_preflight",
        delete_client(
            &server,
            vec![EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, LATE],
        )
        .delete_volume(&ctx, input(false)),
    )
    .await
    .unwrap_err();
    assert_delete_requests(&server, 6);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);

    let server = delete_server(vec![
        volume_body("AVAILABLE", 1, None, ORDINARY),
        http(ACCEPTED, ""),
        volume_body("DELETING", 1, None, LATE),
        http("404 Not Found", "{}"),
    ]);
    let failure = flow(
        "delete_poll2_rechecks_poll1",
        delete_client(
            &server,
            vec![EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, LATE],
        )
        .delete_volume(&ctx, input(false)),
    )
    .await
    .unwrap_err();
    assert_delete_requests(&server, 7);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);

    let server = delete_server(vec![
        volume_body("AVAILABLE", 1, None, LATE),
        http(ACCEPTED, ""),
        volume_body("DELETING", 1, None, ORDINARY),
        http(
            "404 Not Found",
            r#"{"message":"The volume volume-1 was not found in the requested project inventory"}"#,
        ),
    ]);
    let result = flow(
        "delete_poll2_retires_preflight",
        delete_client(
            &server,
            vec![EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, LATE],
        )
        .delete_volume(&ctx, input(false)),
    )
    .await;
    assert_delete_requests(&server, 7);
    assert_eq!(result.unwrap_err().error().class(), ErrorClass::NotSettled);
}

#[tokio::test]
async fn create_settlement_polling_rechecks_acknowledgement_absence_and_continuation() {
    let empty_list = r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#;
    let quote = r#"{"optimumPrice":3200}"#;
    let create_input = || CreateVolumeInput {
        name: "toy-volume".into(),
        zone_id: "zone-1".into(),
        volume_type_id: "type-1".into(),
        size: 1,
        max_price: 3200.0,
        ..Default::default()
    };
    let clean_ack = r#"{"data":{"uuid":"volume-1"}}"#;
    let dirty_ack = format!(r#"{{"data":{{"uuid":"volume-1"}},"ignored":"{LATE}"}}"#);
    let dirty_404 = format!(r#"{{"ignored":"{LATE}"}}"#);
    let (ctx, _) = RequestContext::new();

    for (replies, tokens, expected_requests, expect_ok) in [
        (
            vec![
                response(empty_list),
                response(quote),
                http(ACCEPTED, &dirty_ack),
                volume_body("CREATING", 1, None, ORDINARY),
                volume_body("AVAILABLE", 1, None, ORDINARY),
            ],
            vec![EARLY, EARLY, EARLY, EARLY, LATE],
            4,
            false,
        ),
        (
            vec![
                response(empty_list),
                response(quote),
                http(ACCEPTED, clean_ack),
                http("404 Not Found", &dirty_404),
                volume_body("AVAILABLE", 1, None, ORDINARY),
            ],
            vec![EARLY, EARLY, EARLY, EARLY, LATE],
            4,
            false,
        ),
        (
            vec![
                response(empty_list),
                response(quote),
                http(ACCEPTED, clean_ack),
                http("404 Not Found", &dirty_404),
                volume_body("AVAILABLE", 1, None, ORDINARY),
            ],
            vec![EARLY; 5],
            5,
            true,
        ),
        (
            vec![
                response(empty_list),
                response(quote),
                http(ACCEPTED, clean_ack),
                volume_body("CREATING", 1, None, LATE),
                volume_body("AVAILABLE", 1, None, ORDINARY),
            ],
            vec![EARLY, EARLY, EARLY, EARLY, LATE],
            4,
            false,
        ),
        (
            vec![
                response(empty_list),
                response(quote),
                http(ACCEPTED, clean_ack),
                http("404 Not Found", &dirty_404),
                volume_body("CREATING", 1, None, ORDINARY),
                volume_body("AVAILABLE", 1, None, ORDINARY),
            ],
            vec![EARLY, EARLY, EARLY, EARLY, EARLY, LATE],
            6,
            true,
        ),
    ] {
        let server = Server::start(replies);
        let result = sequenced_client(&server, tokens)
            .create_volume(&ctx, create_input())
            .await;
        assert_eq!(server.requests(), expected_requests);
        if expect_ok {
            assert_eq!(result.unwrap().volume.status, "AVAILABLE");
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
        }
    }
}

#[tokio::test]
async fn resize_settlement_polling_rechecks_continuation() {
    let quote = r#"{"optimumPrice":3200}"#;
    let resize_input = || ResizeVolumeInput {
        volume_id: "volume-1".into(),
        size: 2,
        max_price: 3200.0,
        ..Default::default()
    };
    let (ctx, _) = RequestContext::new();

    for (rotated, expected_requests) in [(true, 4), (false, 5)] {
        let server = Server::start(vec![
            volume_body("AVAILABLE", 1, None, ORDINARY),
            response(quote),
            http(ACCEPTED, ""),
            volume_body("RESIZING", 1, None, LATE),
            volume_body("AVAILABLE", 2, None, ORDINARY),
        ]);
        let tokens = if rotated {
            vec![EARLY, EARLY, EARLY, EARLY, LATE]
        } else {
            vec![EARLY; 5]
        };
        let result = sequenced_client(&server, tokens)
            .resize_volume(&ctx, resize_input())
            .await;
        assert_eq!(server.requests(), expected_requests);
        if rotated {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
        } else {
            assert_eq!(result.unwrap().volume.size, 2);
        }
    }
}
