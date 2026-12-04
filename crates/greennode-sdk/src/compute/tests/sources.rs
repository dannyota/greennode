mod paid;
mod settlement;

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
use crate::{CredentialsProvider, Error, ErrorClass, Token, WriteDispatch};

const EARLY: &str = "synthetic-early-compute-source";
const LATE: &str = "synthetic-late-compute-source";
const ORDINARY: &str = "unused-compute-source-field";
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

fn sequenced_client(server: &TestServer, region: &str, tokens: Vec<&'static str>) -> Client {
    let clock = crate::testing::clock_advancing_on_sleep(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        Duration::from_secs(5),
    );
    let config = Config::new(
        ConfigOptions::default()
            .with_region(region.into())
            .with_project_id("project-1".into())
            .with_clock(Arc::new(clock))
            .with_credentials_provider(Sequence::new(tokens))
            .with_endpoint_overrides(EndpointOverrides {
                vserver: Some(format!("{}/", server.origin)),
                portal: Some(format!("{}/portal/", server.origin)),
                ..Default::default()
            }),
    )
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    Client::new(&config)
}

async fn flow<T>(name: &'static str, operation: impl Future<Output = T>) -> T {
    exit::flow::fixture_scope(name, &[], None, operation).await
}

fn reply(body: Value) -> Response {
    response(&body.to_string())
}

fn server_body(status: &str, flavor: &str, extra: &str) -> Response {
    reply(json!({
        "data": {
            "uuid": "server-1",
            "name": "example",
            "status": status,
            "bootVolumeId": "volume-boot",
            "flavor": {"flavorId": flavor},
            "ignored": extra,
        }
    }))
}

fn quote_body(price: f64, extra: &str) -> Response {
    reply(json!({
        "optimumPrice": price,
        "originalPrice": price,
        "discountPrice": 0,
        "discountPercent": 0,
        "propertiesPrice": [],
        "ignored": extra,
    }))
}

#[tokio::test]
async fn unrelated_dirty_receipt_does_not_block_empty_compute_reads_and_writes() {
    let server = TestServer::start(vec![
        server_body("ACTIVE", "flavor-1", ORDINARY),
        reply(json!({
            "listData": [],
            "page": 1,
            "pageSize": 9999,
            "totalPage": 0,
            "totalItem": 0,
        })),
        reply(json!({
            "data": {"uuid": "group-1", "name": "grp", "description": "desc"}
        })),
        reply(json!({
            "listData": [],
            "page": 1,
            "pageSize": 10000,
            "totalPage": 0,
            "totalItem": 0,
        })),
        http("204 No Content", ""),
    ]);
    let client = sequenced_client(&server, "hcm-3", vec![LATE; 5]);
    let (ctx, _) = RequestContext::new();
    let dirty_evidence = || {
        let evidence = Evidence::for_write();
        let held = evidence
            .retain_test_receipt(
                "unrelated.Read",
                format!(r#"{{"note":"{LATE}"}}"#).as_bytes(),
            )
            .unwrap();
        (evidence, held)
    };
    exit::scope(async {
        crate::testing::flow_origin_text("project-1");
        let (mut evidence, _held) = dirty_evidence();
        let srv = client
            .server_detail::<()>(&ctx, "server-1", &mut evidence)
            .await
            .unwrap();
        assert_eq!(srv.uuid, "server-1");

        let (mut evidence, _held) = dirty_evidence();
        let page = client
            .server_page::<()>(&ctx, 1, 10000, &mut evidence)
            .await
            .unwrap();
        assert_eq!(page.total_item, 0);

        let (mut evidence, _held) = dirty_evidence();
        let group = client
            .group_detail::<()>(&ctx, "group-1", &mut evidence)
            .await
            .unwrap();
        assert_eq!(group.uuid, "group-1");

        let (mut evidence, _held) = dirty_evidence();
        let groups = client
            .group_page::<()>(
                &ctx,
                &ListServerGroupsInput {
                    name: "independent-filter".into(),
                    offset: 17,
                    limit: 12345,
                },
                &mut evidence,
            )
            .await
            .unwrap();
        assert_eq!(groups.total_item, 0);

        let delete = super::mutation::Mutation {
            id: "compute.DeleteSSHKey",
            template: "v2/{}/sshKeys/{}",
            method: http::Method::DELETE,
            retry: crate::wire::product::redirect::Retry::Repeatable,
            success: &[http::StatusCode::NO_CONTENT],
            overflow_overrides_status: false,
        };
        let empty = crate::wire::product::guard::SourceSet::default();
        let (mut evidence, _held) = dirty_evidence();
        let _ = client
            .send_mutation::<()>(
                &ctx,
                &delete,
                (&["key-1"], None),
                false,
                &empty,
                &mut evidence,
            )
            .await
            .unwrap();
    })
    .await;
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn response_independent_compute_operations_pass_flow_check() {
    let empty_page = json!({
        "listData": [],
        "page": 1,
        "pageSize": 10,
        "totalPage": 0,
        "totalItem": 0,
    });
    let server = TestServer::start(vec![
        reply(empty_page.clone()),
        server_body("ACTIVE", "flavor-1", ORDINARY),
        reply(json!({"data": "console ok"})),
        reply(empty_page.clone()),
        reply(json!({"data": {"id": "key-1", "name": "k", "pubKey": "ssh-ed25519 AAAA"}})),
        reply(empty_page.clone()),
        reply(json!({"data": {"uuid": "group-1", "name": "grp"}})),
        reply(json!({"data": [{"uuid": "pol-1", "name": "soft-anti-affinity"}]})),
        reply(json!({"images": []})),
        reply(json!({"images": []})),
        reply(empty_page),
        reply(json!({"flavorZones": []})),
        reply(json!({"data": {"uuid": "server-1", "name": "renamed"}})),
        http(
            "201 Created",
            r#"{"data":{"uuid":"group-1","name":"grp","policyId":"pol-1"}}"#,
        ),
        http(
            "201 Created",
            r#"{"data":{"id":"key-1","name":"k","pubKey":"ssh-ed25519 AAAA","privateKey":"toy-priv"}}"#,
        ),
        http(
            "201 Created",
            r#"{"data":{"id":"key-2","name":"k2","pubKey":"ssh-ed25519 AAAA"}}"#,
        ),
        http("204 No Content", ""),
    ]);
    let client = sequenced_client(&server, "hcm-3", vec![EARLY; 17]);
    let (ctx, _) = RequestContext::new();
    flow("response_independent_compute_ops", async {
        client
            .list_servers(&ctx, ListServersInput::default())
            .await
            .unwrap();
        client
            .get_server(&ctx, GetServerInput::new("server-1"))
            .await
            .unwrap();
        client
            .get_server_console_log(
                &ctx,
                GetServerConsoleLogInput {
                    server_id: "server-1".into(),
                },
            )
            .await
            .unwrap();
        client
            .list_ssh_keys(&ctx, ListSshKeysInput::default())
            .await
            .unwrap();
        client
            .get_ssh_key(
                &ctx,
                GetSshKeyInput {
                    ssh_key_id: "key-1".into(),
                },
            )
            .await
            .unwrap();
        client
            .list_server_groups(&ctx, ListServerGroupsInput::default())
            .await
            .unwrap();
        client
            .get_server_group(
                &ctx,
                GetServerGroupInput {
                    server_group_id: "group-1".into(),
                },
            )
            .await
            .unwrap();
        client
            .list_server_group_policies(&ctx, ListServerGroupPoliciesInput::default())
            .await
            .unwrap();
        client
            .list_os_images(&ctx, ListOsImagesInput::default())
            .await
            .unwrap();
        client
            .list_gpu_images(&ctx, ListGpuImagesInput::default())
            .await
            .unwrap();
        client
            .list_user_images(&ctx, ListUserImagesInput::default())
            .await
            .unwrap();
        client
            .list_flavor_zones(&ctx, ListFlavorZonesInput::default())
            .await
            .unwrap();
        client
            .rename_server(
                &ctx,
                RenameServerInput {
                    server_id: "server-1".into(),
                    name: "renamed".into(),
                },
            )
            .await
            .unwrap();
        client
            .create_server_group(
                &ctx,
                CreateServerGroupInput {
                    name: "grp".into(),
                    policy_id: "pol-1".into(),
                    description: String::new(),
                },
            )
            .await
            .unwrap();
        client
            .create_ssh_key(&ctx, CreateSshKeyInput { name: "k".into() })
            .await
            .unwrap();
        client
            .import_ssh_key(
                &ctx,
                ImportSshKeyInput {
                    name: "k2".into(),
                    public_key: "ssh-ed25519 AAAA".into(),
                },
            )
            .await
            .unwrap();
        client
            .delete_ssh_key(
                &ctx,
                DeleteSshKeyInput {
                    ssh_key_id: "key-2".into(),
                },
            )
            .await
            .unwrap();
    })
    .await;
    assert_eq!(server.requests(), 17);
}

#[tokio::test]
async fn resize_server_quote_rechecks_preflight_server_before_peer() {
    for (extra, tokens, expected_requests, expect_ok) in [
        (LATE, vec![EARLY, LATE, LATE], 1, false),
        (ORDINARY, vec![EARLY, EARLY, EARLY], 3, true),
    ] {
        let server = TestServer::start(vec![
            server_body("ACTIVE", "flavor-1", extra),
            quote_body(20.0, ORDINARY),
            http(ACCEPTED, ""),
        ]);
        let client = sequenced_client(&server, "hcm-3", tokens);
        let (ctx, _) = RequestContext::new();
        let result = flow(
            "resize_server_quote_source",
            client.resize_server(
                &ctx,
                ResizeServerInput {
                    server_id: "server-1".into(),
                    flavor_id: "flavor-2".into(),
                    max_price: 25.0,
                    no_wait: true,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        if expect_ok {
            assert_eq!(result.unwrap().quoted_adjustment, 20.0);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(failure.error().has_identity(ErrorClass::InvalidInput));
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn server_actions_write_rechecks_preflight_and_price_sources() {
    let (ctx, _) = RequestContext::new();
    for (extra, expected_requests, expect_ok) in [(LATE, 1, false), (ORDINARY, 2, true)] {
        let server = TestServer::start(vec![
            server_body("STOPPED", "flavor-1", extra),
            http(ACCEPTED, ""),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, LATE]);
        let result = flow(
            "start_server_write_source",
            client.start_server(
                &ctx,
                StartServerInput {
                    server_id: "server-1".into(),
                    no_wait: true,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }

        let server = TestServer::start(vec![
            server_body("ACTIVE", "flavor-1", extra),
            http(ACCEPTED, ""),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, LATE]);
        let result = flow(
            "stop_server_write_source",
            client.stop_server(
                &ctx,
                StopServerInput {
                    server_id: "server-1".into(),
                    no_wait: true,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }

        let server = TestServer::start(vec![
            server_body("ACTIVE", "flavor-1", extra),
            http(ACCEPTED, ""),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, LATE]);
        let result = flow(
            "reboot_server_write_source",
            client.reboot_server(
                &ctx,
                RebootServerInput {
                    server_id: "server-1".into(),
                    no_wait: true,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }

    for (server_extra, quote_extra, tokens, expected_requests, expect_ok) in [
        (LATE, ORDINARY, vec![EARLY, EARLY, LATE], 2, false),
        (ORDINARY, LATE, vec![EARLY, EARLY, LATE], 2, false),
        (ORDINARY, ORDINARY, vec![EARLY, EARLY, "20.00"], 2, false),
        (ORDINARY, ORDINARY, vec![EARLY, EARLY, EARLY], 3, true),
    ] {
        let server = TestServer::start(vec![
            server_body("ACTIVE", "flavor-1", server_extra),
            quote_body(20.0, quote_extra),
            http(ACCEPTED, ""),
        ]);
        let client = sequenced_client(&server, "hcm-3", tokens);
        let result = flow(
            "resize_server_write_sources",
            client.resize_server(
                &ctx,
                ResizeServerInput {
                    server_id: "server-1".into(),
                    flavor_id: "flavor-2".into(),
                    max_price: 25.0,
                    no_wait: true,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn server_group_writes_recheck_preflight_sources() {
    let (ctx, _) = RequestContext::new();
    for (extra, tokens, expected_requests, expected_dispatch, expect_ok) in [
        (
            LATE,
            vec![EARLY, LATE, LATE],
            1,
            WriteDispatch::NotSent,
            false,
        ),
        (
            LATE,
            vec![EARLY, EARLY, LATE],
            2,
            WriteDispatch::MayHaveBeenSent,
            false,
        ),
        (
            ORDINARY,
            vec![EARLY, EARLY, LATE],
            3,
            WriteDispatch::NotAWrite,
            true,
        ),
    ] {
        let server = TestServer::start(vec![
            reply(json!({
                "data": {"uuid": "group-1", "name": "old", "description": "desc", "ignored": extra}
            })),
            http("200 OK", ""),
            reply(json!({
                "data": {"uuid": "group-1", "name": "new", "description": "desc"}
            })),
        ]);
        let client = sequenced_client(&server, "hcm-3", tokens);
        let result = flow(
            "update_server_group_source",
            client.update_server_group(
                &ctx,
                UpdateServerGroupInput {
                    server_group_id: "group-1".into(),
                    name: Some("new".into()),
                    description: None,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), expected_dispatch);
            if expected_dispatch == WriteDispatch::MayHaveBeenSent {
                assert_eq!(failure.error().class(), ErrorClass::NotSettled);
                assert!(failure.partial().is_none());
            }
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }

    for (extra, expected_requests, expect_ok) in [(LATE, 1, false), (ORDINARY, 2, true)] {
        let server = TestServer::start(vec![
            reply(json!({
                "listData": [{"uuid": "group-1", "name": "grp", "servers": [], "ignored": extra}],
                "page": 1,
                "pageSize": 10000,
                "totalPage": 1,
                "totalItem": 1,
            })),
            http("204 No Content", ""),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, LATE]);
        let result = flow(
            "delete_server_group_source",
            client.delete_server_group(
                &ctx,
                DeleteServerGroupInput {
                    server_group_id: "group-1".into(),
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn ssh_key_discard_rechecks_ownership_acknowledgement_before_delete() {
    let (ctx, _) = RequestContext::new();
    for (extra, expected_requests, expected_discarded) in [(LATE, 1, false), (ORDINARY, 2, true)] {
        let server = TestServer::start(vec![
            http(
                "201 Created",
                &json!({
                    "data": {
                        "id": "key-1",
                        "name": "k",
                        "pubKey": "ssh-ed25519 AAAA",
                        "privateKey": "toy-private-key",
                        "ignored": extra,
                    }
                })
                .to_string(),
            ),
            http("204 No Content", ""),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, LATE]);
        let discarded = flow("ssh_key_discard_source", async {
            let mut created = client
                .create_ssh_key(&ctx, CreateSshKeyInput { name: "k".into() })
                .await
                .unwrap();
            created.discard_after_delivery_failure().await
        })
        .await;
        assert_eq!(discarded, expected_discarded);
        assert_eq!(server.requests(), expected_requests);
    }
}
