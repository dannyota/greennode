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
use crate::wire::product::{evidence::Evidence, exit};
use crate::{CredentialsProvider, ErrorClass, Token, WriteDispatch};

const EARLY: &str = "synthetic-early-volume-paid";
const LATE: &str = "synthetic-late-volume-paid";
const ORDINARY: &str = "unused-volume-paid-field";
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

fn list_page(page: i64, total: i64, uuid: &str, name: &str, extra: &str) -> Response {
    reply(json!({
        "listData": [{"uuid": uuid, "name": name, "ignored": extra}],
        "page": page,
        "pageSize": 1,
        "totalPage": total,
        "totalItem": total,
    }))
}

fn empty_list(extra: &str) -> Response {
    reply(json!({
        "listData": [],
        "page": 1,
        "pageSize": 10000,
        "totalPage": 0,
        "totalItem": 0,
        "ignored": extra,
    }))
}

fn volume_detail(size: u64, extra: &str) -> Response {
    reply(json!({
        "data": {
            "uuid": "volume-1",
            "name": "toy-volume",
            "size": size,
            "status": "AVAILABLE",
            "volumeTypeId": "type-1",
            "serverId": null,
            "serverIdList": [],
            "ignored": extra,
        }
    }))
}

fn quote_body(price: f64, extra: &str) -> Response {
    reply(json!({
        "optimumPrice": price,
        "ignored": extra,
    }))
}

fn create_input() -> CreateVolumeInput {
    CreateVolumeInput {
        name: "toy-volume".into(),
        zone_id: "zone-1".into(),
        volume_type_id: "type-1".into(),
        size: 1,
        max_price: 3200.0,
        no_wait: true,
        ..Default::default()
    }
}

fn resize_input() -> ResizeVolumeInput {
    ResizeVolumeInput {
        volume_id: "volume-1".into(),
        size: 2,
        max_price: 3200.0,
        no_wait: true,
    }
}

#[tokio::test]
async fn create_volume_rechecks_duplicate_pages_and_quote_receipt_independently() {
    let ack = || http(ACCEPTED, r#"{"data":{"uuid":"volume-1"}}"#);
    let (ctx, _) = RequestContext::new();

    let server = Server::start(vec![
        list_page(1, 2, "volume-other-1", "other-1", LATE),
        list_page(2, 2, "volume-other-2", "other-2", ORDINARY),
        quote_body(3200.0, ORDINARY),
        ack(),
    ]);
    let failure = flow(
        "create_page2_rechecks_page1",
        sequenced_client(&server, vec![EARLY, LATE, LATE, LATE])
            .create_volume(&ctx, create_input()),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().has_identity(ErrorClass::InvalidInput));
    assert!(!format!("{failure:?}").contains(LATE));

    let server = Server::start(vec![
        list_page(1, 1, "volume-other-1", "other-1", LATE),
        quote_body(3200.0, ORDINARY),
        ack(),
    ]);
    let failure = flow(
        "create_quote_rechecks_preflight",
        sequenced_client(&server, vec![EARLY, LATE, LATE]).create_volume(&ctx, create_input()),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().has_identity(ErrorClass::InvalidInput));
    assert!(!format!("{failure:?}").contains(LATE));

    for (replies, tokens, expected_requests, expect_ok) in [
        (
            vec![
                list_page(1, 1, "volume-other-1", "other-1", LATE),
                quote_body(3200.0, ORDINARY),
                ack(),
            ],
            vec![EARLY, EARLY, LATE],
            2,
            false,
        ),
        (
            vec![empty_list(ORDINARY), quote_body(3200.0, LATE), ack()],
            vec![EARLY, EARLY, LATE],
            2,
            false,
        ),
        (
            vec![empty_list(ORDINARY), quote_body(49.999, ORDINARY), ack()],
            vec![EARLY, EARLY, "50.00"],
            2,
            false,
        ),
        (
            vec![
                list_page(1, 2, "volume-other-1", "other-1", ORDINARY),
                list_page(2, 2, "volume-other-2", "other-2", ORDINARY),
                quote_body(3200.0, ORDINARY),
                ack(),
            ],
            vec![EARLY; 4],
            4,
            true,
        ),
    ] {
        let server = Server::start(replies);
        let result = flow(
            "create_write_sources",
            sequenced_client(&server, tokens).create_volume(&ctx, create_input()),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        if expect_ok {
            let out = result.unwrap();
            assert_eq!(out.volume.uuid, "volume-1");
            assert_eq!(out.monthly_price, 3200.0);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(failure.error().has_identity(ErrorClass::InvalidInput));
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn resize_volume_rechecks_preflight_and_quote_receipt_independently() {
    let (ctx, _) = RequestContext::new();

    let server = Server::start(vec![
        volume_detail(1, LATE),
        quote_body(3200.0, ORDINARY),
        http(ACCEPTED, ""),
    ]);
    let failure = flow(
        "resize_quote_rechecks_preflight",
        sequenced_client(&server, vec![EARLY, LATE, LATE]).resize_volume(&ctx, resize_input()),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().has_identity(ErrorClass::InvalidInput));
    assert!(!format!("{failure:?}").contains(LATE));

    for (replies, tokens, expected_requests, expect_ok) in [
        (
            vec![
                volume_detail(1, LATE),
                quote_body(3200.0, ORDINARY),
                http(ACCEPTED, ""),
            ],
            vec![EARLY, EARLY, LATE],
            2,
            false,
        ),
        (
            vec![
                volume_detail(1, ORDINARY),
                quote_body(3200.0, LATE),
                http(ACCEPTED, ""),
            ],
            vec![EARLY, EARLY, LATE],
            2,
            false,
        ),
        (
            vec![
                volume_detail(1, ORDINARY),
                quote_body(49.999, ORDINARY),
                http(ACCEPTED, ""),
            ],
            vec![EARLY, EARLY, "50.00"],
            2,
            false,
        ),
        (
            vec![
                volume_detail(1, ORDINARY),
                quote_body(3200.0, ORDINARY),
                http(ACCEPTED, ""),
            ],
            vec![EARLY; 3],
            3,
            true,
        ),
    ] {
        let server = Server::start(replies);
        let result = flow(
            "resize_write_sources",
            sequenced_client(&server, tokens).resize_volume(&ctx, resize_input()),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        if expect_ok {
            let out = result.unwrap();
            assert_eq!(out.quoted_adjustment, 3200.0);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(failure.error().has_identity(ErrorClass::InvalidInput));
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn list_volumes_by_server_source_rechecks_declared_sources_without_legacy_guard() {
    use crate::wire::product::guard::SourceSet;

    let (ctx, _) = RequestContext::new();
    let empty = SourceSet::default();

    let server = Server::start(vec![
        response(r#"[{"uuid":"volume-1"}]"#),
        volume_detail(1, ORDINARY),
    ]);
    let client = sequenced_client(&server, vec![EARLY, EARLY]);
    let kept = flow("list_volumes_by_server_source_flow", async {
        exit::scope(async {
            let mut evidence = Evidence::for_write();
            let checkpoint = evidence.guard_checkpoint();
            let inventory = client
                .list_volumes_by_server_source(&ctx, "server-1", &mut evidence, &empty)
                .await
                .unwrap();
            assert_eq!(evidence.guard_checkpoint(), checkpoint);
            let sources = inventory.sources().unwrap().clone();
            let list = inventory.into_checked(&evidence).unwrap();
            assert_eq!(list.items.len(), 1);
            let detail = client
                .get_volume_source(&ctx, &list.items[0].uuid, &mut evidence, &sources)
                .await
                .unwrap();
            assert_eq!(evidence.guard_checkpoint(), checkpoint);
            detail.into_checked(&evidence).unwrap()
        })
        .await
    })
    .await;
    assert_eq!(kept.uuid, "volume-1");
    assert_eq!(server.requests(), 2);

    let server = Server::start(vec![response(r#"[{"uuid":"volume-1"}]"#)]);
    let client = sequenced_client(&server, vec![LATE]);
    exit::scope(async {
        let mut evidence = Evidence::for_write();
        let dirty = format!(r#"{{"ignored":"{LATE}"}}"#);
        assert!(evidence.keep_guard_for_test("unrelated.Read", dirty.as_bytes()));
        let inventory = client
            .list_volumes_by_server_source(&ctx, "server-1", &mut evidence, &empty)
            .await
            .unwrap();
        assert_eq!(inventory.into_checked(&evidence).unwrap().items.len(), 1);
    })
    .await;
    assert_eq!(server.requests(), 1);

    let server = Server::start(vec![volume_detail(1, LATE), response("[]")]);
    let client = sequenced_client(&server, vec![EARLY, LATE]);
    let result = exit::scope(async {
        let mut evidence = Evidence::for_write();
        let preflight = client
            .get_volume_source(&ctx, "volume-1", &mut evidence, &empty)
            .await
            .unwrap();
        let declared = preflight.sources().unwrap().clone();
        client
            .list_volumes_by_server_source(&ctx, "server-1", &mut evidence, &declared)
            .await
    })
    .await;
    assert!(result.is_err());
    assert_eq!(server.requests(), 1);
}
