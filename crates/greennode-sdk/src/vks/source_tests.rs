use super::*;
use crate::testing::flow_check_scope;
use crate::wire::product::{evidence::Evidence, exit, guard::Guarded};
use crate::wire::test_server::{Response, Server};
use crate::{
    Clock, ConfigOptions, CredentialsProvider, EndpointOverrides, Secret, TestClock, Token,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const EARLY: &str = "toy-vks-early-bearer";
const LATE: &str = "toy-vks-late-bearer";
const CALLER: &str = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;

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

struct PollClock(TestClock);

impl PollClock {
    fn new() -> Arc<Self> {
        Arc::new(Self(TestClock::new(time::OffsetDateTime::UNIX_EPOCH)))
    }
}

impl Clock for PollClock {
    fn utc_now(&self) -> time::OffsetDateTime {
        self.0.utc_now()
    }

    fn monotonic_now(&self) -> tokio::time::Instant {
        self.0.monotonic_now()
    }

    fn sleep_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let remaining = deadline.saturating_duration_since(self.0.monotonic_now());
        if !remaining.is_zero() && remaining <= Duration::from_secs(10) {
            Box::pin(async move { self.0.advance(remaining) })
        } else {
            self.0.sleep_until(deadline)
        }
    }
}

fn response(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn client_with_tokens(server: &Server, tokens: Vec<&'static str>) -> Client {
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_credentials_provider(Sequence::new(tokens))
            .with_clock(PollClock::new())
            .with_endpoint_overrides(EndpointOverrides {
                vks: Some(format!("{}/vks-api/", server.origin)),
                dashboard: Some(format!("{}/dashboard/", server.origin)),
                ..Default::default()
            }),
    )
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    Client::new(&config)
}

fn create_input(no_wait: bool) -> CreateClusterInput {
    let mut input = CreateClusterInput::new(
        "cluster".into(),
        "v1".into(),
        "vpc-1".into(),
        "subnet-1".into(),
        "10.20.0.0/16".into(),
        "group".into(),
        1,
        "flavor-1".into(),
        "ubuntu".into(),
        20,
        "disk-1".into(),
        vec!["security-1".into()],
        "key-1".into(),
    );
    input.no_wait = no_wait;
    input
}

fn dirty_evidence(for_write: bool) -> (Evidence, Guarded<()>) {
    let dirty = format!(r#"{{"note":"{LATE}"}}"#);
    let evidence = if for_write {
        Evidence::for_write()
    } else {
        Evidence::new()
    };
    let held = evidence
        .retain_test_receipt("test.unrelated", dirty.as_bytes())
        .unwrap();
    (evidence, held)
}

#[tokio::test]
async fn unrelated_dirty_receipt_does_not_block_empty_vks_operations() {
    let server = Server::start(vec![
        response(
            "200 OK",
            r#"{"maxClusters":1,"numClusters":0,"maxNodeGroupsPerCluster":1,"maxNodesPerNodeGroup":1}"#,
        ),
        response("200 OK", "[]"),
        response("200 OK", r#"{"items":[],"total":0,"page":0,"pageSize":10}"#),
        response("202 Accepted", r#"{"id":"cluster-1","status":"CREATING"}"#),
        response(
            "200 OK",
            r#"{"id":"independent-cluster","status":"ACTIVE"}"#,
        ),
    ]);
    let client = client_with_tokens(&server, vec![LATE; 5]);
    let base = crate::endpoint::Base::parse(&format!("{}/vks-api/", server.origin)).unwrap();
    let (ctx, _) = RequestContext::new();
    exit::scope(async {
        let (mut evidence, _held) = dirty_evidence(false);
        let quota: Result<QuotaResponse, Failure<GetQuotaOutput>> = client
            .read_with_evidence(&ctx, &read_operation(QUOTA, "v1/quota"), &[], &mut evidence)
            .await;
        assert!(quota.is_ok());

        let (mut evidence, _held) = dirty_evidence(false);
        let versions: Result<Versions, Failure<ListClusterVersionsOutput>> = client
            .read_with_evidence(
                &ctx,
                &read_operation(VERSIONS, "v1/cluster-versions"),
                &[],
                &mut evidence,
            )
            .await;
        assert!(versions.is_ok());

        let (mut evidence, _held) = dirty_evidence(false);
        let clusters: Result<ClusterPage, Failure<ListClustersOutput>> = client
            .read_with_evidence(
                &ctx,
                &read_operation(CLUSTERS, "v1/clusters"),
                &[("page", "0"), ("pageSize", "10")],
                &mut evidence,
            )
            .await;
        assert!(clusters.is_ok());

        let (mut evidence, _held) = dirty_evidence(true);
        let created = client
            .create_cluster_with_evidence(&ctx, create_input(true), &base, &mut evidence)
            .await;
        assert!(created.is_ok());

        let (mut evidence, _held) = dirty_evidence(true);
        let state = client
            .cluster_state(
                &ctx,
                "independent-cluster",
                &crate::wire::product::guard::SourceSet::default(),
                &mut evidence,
            )
            .await;
        assert!(state.is_ok());
    })
    .await;
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn create_cluster_polling_rechecks_acknowledgement_and_continuation_independently() {
    let clean_ack = r#"{"id":"cluster-1","status":"CREATING"}"#;
    let dirty_ack = format!(r#"{{"id":"cluster-1","status":"CREATING","note":"{LATE}"}}"#);
    let clean_poll = r#"{"id":"cluster-1","status":"CREATING"}"#;
    let dirty_poll = format!(r#"{{"id":"cluster-1","status":"CREATING","note":"{LATE}"}}"#);
    let active = r#"{"id":"cluster-1","status":"ACTIVE"}"#;

    for (ack, poll1, tokens, expected_requests, expect_ok, expect_partial) in [
        (
            dirty_ack.as_str(),
            clean_poll,
            vec![EARLY, LATE],
            1,
            false,
            false,
        ),
        (
            dirty_ack.as_str(),
            clean_poll,
            vec![EARLY, EARLY, LATE],
            2,
            false,
            false,
        ),
        (
            clean_ack,
            dirty_poll.as_str(),
            vec![EARLY, EARLY, LATE],
            2,
            false,
            true,
        ),
        (
            clean_ack,
            dirty_poll.as_str(),
            vec![EARLY, EARLY, EARLY],
            3,
            true,
            false,
        ),
    ] {
        let server = Server::start(vec![
            response("202 Accepted", ack),
            response("200 OK", poll1),
            response("200 OK", active),
        ]);
        let client = client_with_tokens(&server, tokens);
        let base = crate::endpoint::Base::parse(&format!("{}/vks-api/", server.origin)).unwrap();
        let (ctx, _) = RequestContext::new();
        let result = flow_check_scope("vks create polling sources", &[], None, async {
            exit::finish!(
                "vks.CreateCluster",
                client.create_cluster_inner(&ctx, create_input(false), &base)
            )
        })
        .await;
        assert_eq!(server.requests(), expected_requests);
        if expect_ok {
            let output = result.unwrap();
            assert_eq!(output.id, "cluster-1");
            assert_eq!(output.status, "ACTIVE");
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.partial().is_some(), expect_partial);
        }
    }
}

async fn assert_delete_rejects_rotated_bearer(
    tokens: Vec<&'static str>,
    expected_requests: usize,
    sent: bool,
) {
    {
        let server = Server::start(vec![
            response(
                "200 OK",
                r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
            ),
            response("200 OK", r#"{"id":"cluster-1","status":"ACTIVE"}"#),
            response("200 OK", CALLER),
            response("202 Accepted", ""),
            response("404 Not Found", ""),
        ]);
        let client = client_with_tokens(&server, tokens);
        let (ctx, _) = RequestContext::new();
        let failure = flow_check_scope("vks delete bearer lock", &[], None, async {
            exit::finish!(
                "vks.DeleteCluster",
                client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
            )
        })
        .await
        .unwrap_err();
        assert_eq!(
            failure.error().class(),
            if sent {
                ErrorClass::NotSettled
            } else {
                ErrorClass::Api
            }
        );
        assert_eq!(server.requests(), expected_requests);
    }
}

#[tokio::test]
async fn delete_refuses_bearer_change_before_mutation() {
    assert_delete_rejects_rotated_bearer(vec![EARLY, EARLY, LATE], 2, false).await;
}

#[tokio::test]
async fn delete_refuses_bearer_change_before_confirmation() {
    assert_delete_rejects_rotated_bearer(vec![EARLY, EARLY, EARLY, EARLY, LATE], 4, true).await;
}

#[tokio::test]
async fn delete_rechecks_caller_for_the_mutation_route() {
    let caller = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    let server = Server::start(vec![
        response("200 OK", caller),
        response("200 OK", r#"{"id":"cluster-1","status":"ACTIVE"}"#),
        response("200 OK", caller),
        response("202 Accepted", ""),
    ]);
    let client = client_with_tokens(&server, vec![EARLY; 4]);
    let (ctx, _) = RequestContext::new();
    let mut input = DeleteClusterInput::new("cluster-1");
    input.no_wait = true;
    let output = flow_check_scope("vks delete mutation identity", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, input)
        )
    })
    .await
    .unwrap();
    assert!(!output.deleted);
    assert_eq!(server.requests(), 4);
    assert!(server.heads()[2].starts_with(b"GET /dashboard/accounts-api/v1/auth/userinfo "));
    assert!(server.heads()[3].starts_with(b"DELETE /vks-api/v1/clusters/cluster-1 "));
}

#[tokio::test]
async fn delete_rejects_bearer_change_during_probe_sequence() {
    let server = Server::start(vec![
        response(
            "200 OK",
            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ),
        response("200 OK", r#"{"id":"cluster-1","status":"ACTIVE"}"#),
    ]);
    let client = client_with_tokens(&server, vec![EARLY, LATE]);
    let (ctx, _) = RequestContext::new();
    let failure = flow_check_scope("vks delete probe bearer change", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /dashboard/accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn delete_rejects_unverified_caller_before_target_read() {
    let server = Server::start(vec![response(
        "200 OK",
        r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#,
    )]);
    let client = client_with_tokens(&server, vec![EARLY]);
    let (ctx, _) = RequestContext::new();
    let failure = flow_check_scope("vks delete unverified caller", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /dashboard/accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn delete_refuses_caller_change_after_preflight_401() {
    let server = Server::start(vec![
        response(
            "200 OK",
            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ),
        response("401 Unauthorized", ""),
        response(
            "200 OK",
            r#"{"userId":"user-2","accountId":1,"userType":"iam-user"}"#,
        ),
        response("200 OK", r#"{"id":"cluster-1","status":"ACTIVE"}"#),
        response("202 Accepted", ""),
        response("404 Not Found", ""),
    ]);
    let client = client_with_tokens(&server, vec![EARLY, EARLY, LATE, LATE, LATE, LATE]);
    let (ctx, _) = RequestContext::new();
    let failure = flow_check_scope("vks caller changes after 401", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn delete_restarts_preflight_after_first_probe_401() {
    let server = Server::start(vec![
        response("401 Unauthorized", ""),
        response(
            "200 OK",
            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ),
        response("200 OK", r#"{"id":"cluster-1","status":"ACTIVE"}"#),
        response("200 OK", CALLER),
        response("202 Accepted", ""),
        response("404 Not Found", ""),
    ]);
    let client = client_with_tokens(&server, vec![EARLY, LATE, LATE, LATE, LATE, LATE]);
    let (ctx, _) = RequestContext::new();
    let result = flow_check_scope("vks delete 401 restart", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap();
    assert!(result.deleted);
    assert_eq!(server.requests(), 6);
    assert!(server.heads()[0].starts_with(b"GET /dashboard/accounts-api/v1/auth/userinfo "));
    assert!(server.heads()[1].starts_with(b"GET /dashboard/accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn delete_second_probe_401_is_unauthorized() {
    let server = Server::start(vec![
        response("401 Unauthorized", ""),
        response("401 Unauthorized", ""),
    ]);
    let client = client_with_tokens(&server, vec![EARLY, LATE]);
    let (ctx, _) = RequestContext::new();
    let failure = flow_check_scope("vks delete second 401", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Auth);
    assert_eq!(server.requests(), 2);
    assert!(server.heads()[0].starts_with(b"GET /dashboard/accounts-api/v1/auth/userinfo "));
    assert!(server.heads()[1].starts_with(b"GET /dashboard/accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn delete_cluster_write_rechecks_preflight_state_receipt() {
    let dirty_preflight = format!(r#"{{"id":"cluster-1","status":"ACTIVE","note":"{LATE}"}}"#);
    for rotated in [true, false] {
        let server = Server::start(vec![
            response(
                "200 OK",
                r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
            ),
            response("200 OK", &dirty_preflight),
            response("200 OK", CALLER),
            response("202 Accepted", ""),
            response("404 Not Found", ""),
        ]);
        let tokens = if rotated {
            vec![EARLY, EARLY, LATE, LATE]
        } else {
            vec![EARLY, EARLY, EARLY, EARLY, EARLY]
        };
        let client = client_with_tokens(&server, tokens);
        let (ctx, _) = RequestContext::new();
        let result = flow_check_scope("vks delete preflight source", &[], None, async {
            exit::finish!(
                "vks.DeleteCluster",
                client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
            )
        })
        .await;
        if rotated {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert_eq!(server.requests(), 2);
        } else {
            assert!(result.unwrap().deleted);
            assert_eq!(server.requests(), 5);
        }
    }
}

#[tokio::test]
async fn delete_cluster_polling_rechecks_continuation_and_preflight() {
    let caller = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    let clean_active = r#"{"id":"cluster-1","status":"ACTIVE"}"#;
    let dirty_active = format!(r#"{{"id":"cluster-1","status":"ACTIVE","note":"{LATE}"}}"#);
    let dirty_deleting = format!(r#"{{"id":"cluster-1","status":"DELETING","note":"{LATE}"}}"#);

    let server = Server::start(vec![
        response("200 OK", caller),
        response("200 OK", clean_active),
        response("200 OK", caller),
        response("202 Accepted", ""),
        response("200 OK", &dirty_deleting),
        response("404 Not Found", ""),
    ]);
    let client = client_with_tokens(&server, vec![EARLY, EARLY, EARLY, EARLY, EARLY, LATE]);
    let (ctx, _) = RequestContext::new();
    let failure = flow_check_scope("vks delete continuation source", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 5);

    let server = Server::start(vec![
        response("200 OK", caller),
        response("200 OK", clean_active),
        response("200 OK", caller),
        response("202 Accepted", ""),
        response("200 OK", &dirty_deleting),
        response("404 Not Found", ""),
    ]);
    let client = client_with_tokens(&server, vec![EARLY, EARLY, EARLY, EARLY, EARLY, EARLY]);
    let output = flow_check_scope("vks delete continuation clean", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap();
    assert!(output.deleted);
    assert_eq!(server.requests(), 6);

    let server = Server::start(vec![
        response("200 OK", caller),
        response("200 OK", &dirty_active),
        response("200 OK", caller),
        response("202 Accepted", ""),
        response("404 Not Found", ""),
    ]);
    let client = client_with_tokens(&server, vec![EARLY, EARLY, EARLY, EARLY, LATE]);
    let failure = flow_check_scope("vks delete poll1 rechecks preflight", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 4);

    let server = Server::start(vec![
        response("200 OK", caller),
        response("200 OK", &dirty_active),
        response("200 OK", caller),
        response("202 Accepted", ""),
        response("200 OK", r#"{"id":"cluster-1","status":"DELETING"}"#),
        response("404 Not Found", ""),
    ]);
    let client = client_with_tokens(&server, vec![EARLY, EARLY, EARLY, EARLY, EARLY, LATE]);
    let failure = flow_check_scope("vks delete poll2 retains preflight", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(server.requests(), 5);

    let dirty_404 = format!(r#"{{"message":"{EARLY}"}}"#);
    let server = Server::start(vec![
        response("200 OK", caller),
        response("200 OK", clean_active),
        response("200 OK", caller),
        response("202 Accepted", ""),
        response("404 Not Found", &dirty_404),
    ]);
    let client = client_with_tokens(&server, vec![EARLY, EARLY, EARLY, EARLY, EARLY]);
    let failure = flow_check_scope("vks delete dirty absence", &[], None, async {
        exit::finish!(
            "vks.DeleteCluster",
            client.delete_cluster_inner(&ctx, DeleteClusterInput::new("cluster-1"))
        )
    })
    .await
    .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 5);
}
