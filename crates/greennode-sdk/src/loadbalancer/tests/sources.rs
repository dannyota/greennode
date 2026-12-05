mod delete_absence;
mod writes;

use super::*;
use crate::wire::product::{evidence::Evidence, exit, operation::RefusedGuard};
use crate::{Clock, CredentialsProvider, TestClock, Token, WriteDispatch};
use serde_json::json;
use std::future::{Future, ready};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::time::Instant;

const LATE: &str = "late-lb-source-canary";

struct PollClock(TestClock);

impl Clock for PollClock {
    fn utc_now(&self) -> time::OffsetDateTime {
        self.0.utc_now()
    }

    fn monotonic_now(&self) -> Instant {
        self.0.monotonic_now()
    }

    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let delay = deadline.saturating_duration_since(self.monotonic_now());
        if !delay.is_zero() && delay <= Duration::from_secs(10) {
            self.0.advance(delay);
        }
        self.0.sleep_until(deadline)
    }
}

struct RotateAfter {
    calls: AtomicUsize,
    after: usize,
    late: &'static str,
}

impl CredentialsProvider for RotateAfter {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        let value = if self.calls.fetch_add(1, Ordering::Relaxed) < self.after {
            CANARY
        } else {
            self.late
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

fn rotating(server: &Server, after: usize) -> Client {
    rotating_with_late(server, after, LATE)
}

fn rotating_with_late(server: &Server, after: usize, late: &'static str) -> Client {
    let clock = PollClock(TestClock::new(time::OffsetDateTime::UNIX_EPOCH));
    client_with_options(
        server,
        CANARY,
        ConfigOptions::default()
            .with_clock(Arc::new(clock))
            .with_credentials_provider(Arc::new(RotateAfter {
                calls: AtomicUsize::new(0),
                after,
                late,
            })),
    )
}

fn traced(mut value: serde_json::Value, dirty: bool) -> Response {
    if dirty {
        value["trace"] = json!(LATE);
    }
    response("200 OK", value.to_string())
}

fn lb(status: &str, package_id: &str, dirty: bool) -> Response {
    traced(
        json!({
            "data": {
                "uuid": "lb-1",
                "packageId": package_id,
                "progressStatus": status,
                "type": "Layer 7",
            }
        }),
        dirty,
    )
}

fn pool_doc(status: &str, dirty: bool) -> Response {
    traced(
        json!({
            "data": {
                "uuid": "pool-1",
                "protocol": "HTTP",
                "loadBalanceMethod": "ROUND_ROBIN",
                "progressStatus": status,
                "members": [{
                    "uuid": "m-1",
                    "address": "10.0.0.1",
                    "protocolPort": 80,
                    "monitorPort": 80,
                    "weight": 1,
                    "backup": false,
                    "name": "m1"
                }]
            }
        }),
        dirty,
    )
}

fn monitor_doc(dirty: bool) -> Response {
    traced(
        json!({
            "data": {
                "healthCheckProtocol": "HTTP",
                "healthyThreshold": 3,
                "unhealthyThreshold": 3,
                "interval": 30,
                "timeout": 5,
                "healthCheckPath": "/",
                "healthCheckMethod": "GET",
                "httpVersion": "1.1",
                "successCode": "200"
            }
        }),
        dirty,
    )
}

fn listener_doc(status: &str, dirty: bool) -> Response {
    traced(
        json!({
            "data": {
                "uuid": "listener-1",
                "protocol": "HTTP",
                "defaultPoolId": "pool-1",
                "timeoutClient": 50,
                "timeoutMember": 50,
                "timeoutConnection": 5,
                "allowedCidrs": "0.0.0.0/0",
                "progressStatus": status
            }
        }),
        dirty,
    )
}

fn policy_doc(status: &str, dirty: bool) -> Response {
    traced(
        json!({
            "data": {
                "uuid": "policy-1",
                "action": "REDIRECT_TO_POOL",
                "redirectPoolId": "pool-1",
                "progressStatus": status,
                "l7Rules": [{
                    "ruleType": "PATH",
                    "compareType": "EQUAL_TO",
                    "ruleValue": "/app"
                }]
            }
        }),
        dirty,
    )
}

fn members_doc(dirty: bool) -> Response {
    traced(
        json!({
            "data": [{
                "uuid": "m-1",
                "address": "10.0.0.1",
                "protocolPort": 80,
                "monitorPort": 80,
                "weight": 1,
                "backup": false,
                "name": "m1"
            }]
        }),
        dirty,
    )
}

fn listeners_doc(dirty: bool) -> Response {
    traced(
        json!({"data": [{"uuid": "listener-1", "defaultPoolId": "other"}]}),
        dirty,
    )
}

fn create_lb_input(no_wait: bool) -> CreateLoadBalancerInput {
    CreateLoadBalancerInput {
        name: "toy-lb".into(),
        package_id: "package-1".into(),
        r#type: "Layer 4".into(),
        scheme: "Internal".into(),
        subnet_id: "subnet-1".into(),
        zone_id: "zone-1".into(),
        max_price: 20.0,
        no_wait,
    }
}

fn resize_lb_input(no_wait: bool) -> ResizeLoadBalancerInput {
    ResizeLoadBalancerInput {
        load_balancer_id: "lb-1".into(),
        package_id: "package-2".into(),
        max_price: 20.0,
        no_wait,
    }
}

fn update_listener_input(no_wait: bool) -> UpdateListenerInput {
    UpdateListenerInput {
        load_balancer_id: "lb-1".into(),
        listener_id: "listener-1".into(),
        timeout_client: Some(60),
        no_wait,
        ..Default::default()
    }
}

fn update_pool_input(no_wait: bool) -> UpdatePoolInput {
    UpdatePoolInput {
        load_balancer_id: "lb-1".into(),
        pool_id: "pool-1".into(),
        algorithm: Some("LEAST_CONNECTIONS".into()),
        no_wait,
        ..Default::default()
    }
}

fn update_policy_input(no_wait: bool) -> UpdatePolicyInput {
    UpdatePolicyInput {
        load_balancer_id: "lb-1".into(),
        listener_id: "listener-1".into(),
        policy_id: "policy-1".into(),
        redirect_pool_id: Some("pool-2".into()),
        no_wait,
        ..Default::default()
    }
}

fn create_policy_input(no_wait: bool) -> CreatePolicyInput {
    CreatePolicyInput {
        load_balancer_id: "lb-1".into(),
        listener_id: "listener-1".into(),
        name: "pol".into(),
        action: "REDIRECT_TO_POOL".into(),
        redirect_pool_id: "pool-1".into(),
        rules: vec![PolicyRuleInput {
            r#type: "PATH".into(),
            compare_type: "EQUAL_TO".into(),
            value: "/app".into(),
        }],
        no_wait,
        ..Default::default()
    }
}

fn create_listener_input(no_wait: bool) -> CreateListenerInput {
    CreateListenerInput {
        load_balancer_id: "lb-1".into(),
        name: "web".into(),
        protocol: "HTTP".into(),
        port: 80,
        allowed_cidrs: vec!["0.0.0.0/0".into()],
        no_wait,
        ..Default::default()
    }
}

fn create_pool_input(no_wait: bool) -> CreatePoolInput {
    CreatePoolInput {
        load_balancer_id: "lb-1".into(),
        name: "backend".into(),
        protocol: "HTTP".into(),
        health_check_protocol: "HTTP".into(),
        no_wait,
        ..Default::default()
    }
}

#[tokio::test]
async fn empty_declaration_write_is_not_blocked_by_unrelated_dirty_receipt() {
    let server = Server::start(vec![response(
        "201 Created",
        r#"{"data":{"uuid":"cert-1","name":"demo"}}"#,
    )]);
    let client = client(&server, CANARY);
    let ctx = RequestContext::new().0;
    let write = super::write::Write {
        id: "loadbalancer.ImportCertificate",
        route: "v2/{}/cas",
        method: http::Method::POST,
        success: &[http::StatusCode::CREATED],
        sensitive: true,
        report_redirect: false,
    };
    let reply = exit::scope(async {
        let mut evidence = Evidence::for_write();
        let _unrelated = evidence
            .retain_test_receipt(
                "unrelated.Read",
                format!(r#"{{"note":"{CANARY}"}}"#).as_bytes(),
            )
            .unwrap();
        client
            .send_once::<ImportCertificateOutput>(
                &ctx,
                &write,
                &[],
                json!({"name": "demo"}),
                &crate::wire::product::guard::SourceSet::default(),
                &mut evidence,
            )
            .await
    })
    .await
    .unwrap();
    assert_eq!(reply.status, http::StatusCode::CREATED);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn resize_wait_ready_rechecks_initial_state_and_busy_continuation() {
    let server = Server::start(vec![
        lb("CREATED", "package-1", true),
        lb("CREATED", "package-1", false),
    ]);
    let failure = rotating(&server, 1)
        .resize_load_balancer(&RequestContext::new().0, resize_lb_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().detail::<RefusedGuard>().is_some());

    let server = Server::start(vec![
        lb("UPDATING", "package-1", false),
        lb("UPDATING", "package-1", true),
        lb("CREATED", "package-1", false),
    ]);
    let failure = rotating(&server, 2)
        .resize_load_balancer(&RequestContext::new().0, resize_lb_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().detail::<RefusedGuard>().is_some());
}

#[tokio::test]
async fn resize_quote_rechecks_initial_state_and_readiness_independently() {
    for dirty in 0..2 {
        let server = Server::start(vec![
            lb("CREATED", "package-1", dirty == 0),
            lb("CREATED", "package-1", dirty == 1),
            traced(json!({"optimumPrice": 9}), false),
        ]);
        let failure = rotating(&server, 2)
            .resize_load_balancer(&RequestContext::new().0, resize_lb_input(true))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert!(failure.error().detail::<RefusedGuard>().is_some());
    }
}

#[tokio::test]
async fn paid_settlement_rechecks_continuation_and_absence_before_next_poll() {
    let server = Server::start(vec![
        traced(json!({"optimumPrice": 9}), false),
        response("202 Accepted", r#"{"uuid":"lb-1"}"#),
        response("404 Not Found", format!(r#"{{"trace":"{LATE}"}}"#)),
        lb("CREATED", "package-1", false),
    ]);
    let failure = rotating(&server, 3)
        .create_load_balancer(&RequestContext::new().0, create_lb_input(false))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));

    let server = Server::start(vec![
        traced(json!({"optimumPrice": 9}), false),
        response("202 Accepted", r#"{"uuid":"lb-1"}"#),
        lb("CREATING", "package-1", true),
        lb("CREATED", "package-1", false),
    ]);
    let failure = rotating(&server, 3)
        .create_load_balancer(&RequestContext::new().0, create_lb_input(false))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));

    let server = Server::start(vec![
        lb("CREATED", "package-1", false),
        lb("CREATED", "package-1", false),
        traced(json!({"optimumPrice": 9}), false),
        response("202 Accepted", ""),
        lb("UPDATING", "package-1", true),
        lb("CREATED", "package-2", false),
    ]);
    let failure = rotating(&server, 5)
        .resize_load_balancer(&RequestContext::new().0, resize_lb_input(false))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 5);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
}

#[tokio::test]
async fn delete_load_balancer_settlement_rechecks_deleting_preflight_and_continuation() {
    let server = Server::start(vec![
        lb("DELETING", "package-1", true),
        response("404 Not Found", "{}"),
    ]);
    let failure = rotating(&server, 1)
        .delete_load_balancer(&RequestContext::new().0, delete_input(false))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));

    let server = Server::start(vec![
        lb("DELETING", "package-1", true),
        lb("DELETING", "package-1", false),
        response("404 Not Found", "{}"),
    ]);
    let failure = rotating(&server, 2)
        .delete_load_balancer(&RequestContext::new().0, delete_input(false))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));

    let server = Server::start(vec![
        lb("CREATED", "package-1", false),
        response("202 Accepted", ""),
        lb("DELETING", "package-1", true),
        response("404 Not Found", "{}"),
    ]);
    let failure = rotating(&server, 3)
        .delete_load_balancer(&RequestContext::new().0, delete_input(false))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));

    let server = Server::start(vec![
        lb("ERROR", "package-1", true),
        response("202 Accepted", ""),
        lb("ERROR", "package-1", false),
        response("404 Not Found", "{}"),
    ]);
    let failure = rotating(&server, 3)
        .delete_load_balancer(&RequestContext::new().0, delete_input(false))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
}

#[tokio::test]
async fn delete_certificate_preflight_500_reconciliation_rechecks_trigger_before_inventory() {
    let server = Server::start(vec![
        response(
            "500 Internal Server Error",
            format!(r#"{{"message":"{LATE}"}}"#),
        ),
        response(
            "200 OK",
            r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#,
        ),
    ]);
    let failure = rotating(&server, 1)
        .delete_certificate(
            &RequestContext::new().0,
            DeleteCertificateInput {
                certificate_id: "cert-1".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(
        failure
            .error()
            .api_error()
            .and_then(crate::ApiError::status),
        Some(500)
    );
}

#[tokio::test]
async fn delete_pool_gated_reads_recheck_listeners_parent_and_absence_independently() {
    let input = |no_wait| DeletePoolInput {
        load_balancer_id: "lb-1".into(),
        pool_id: "pool-1".into(),
        no_wait,
    };
    let server = Server::start(vec![listeners_doc(true), lb("CREATED", "package-1", false)]);
    let failure = rotating(&server, 1)
        .delete_pool(&RequestContext::new().0, input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

    for dirty in 0..2 {
        let server = Server::start(vec![
            listeners_doc(dirty == 0),
            lb("CREATED", "package-1", dirty == 1),
            pool_doc("CREATED", false),
        ]);
        let failure = rotating(&server, 2)
            .delete_pool(&RequestContext::new().0, input(true))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }

    let server = Server::start(vec![
        listeners_doc(false),
        lb("CREATED", "package-1", false),
        pool_doc("CREATED", false),
        response("202 Accepted", ""),
        response("404 Not Found", format!(r#"{{"trace":"{LATE}"}}"#)),
        lb("CREATED", "package-1", false),
    ]);
    let failure = rotating(&server, 5)
        .delete_pool(&RequestContext::new().0, input(false))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 5);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
}

#[tokio::test]
async fn update_pool_monitor_read_rechecks_parent_and_pool_independently() {
    for dirty in 0..2 {
        let server = Server::start(vec![
            lb("CREATED", "package-1", dirty == 0),
            pool_doc("CREATED", dirty == 1),
            monitor_doc(false),
        ]);
        let failure = rotating(&server, 2)
            .update_pool(&RequestContext::new().0, update_pool_input(true))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert!(failure.error().detail::<RefusedGuard>().is_some());
    }
}

#[tokio::test]
async fn member_prepare_and_confirm_reads_recheck_parent_pool_and_settlement() {
    let add = |no_wait| AddPoolMemberInput {
        load_balancer_id: "lb-1".into(),
        pool_id: "pool-1".into(),
        address: "10.0.0.2".into(),
        port: 80,
        no_wait,
        ..Default::default()
    };
    for dirty in 0..2 {
        let server = Server::start(vec![
            lb("CREATED", "package-1", dirty == 0),
            pool_doc("CREATED", dirty == 1),
            members_doc(false),
        ]);
        let failure = rotating(&server, 2)
            .add_pool_member(&RequestContext::new().0, add(true))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }

    for (dirty_pool, rotate_at, expected) in [(true, 5, 5), (false, 6, 6)] {
        let server = Server::start(vec![
            lb("CREATED", "package-1", false),
            pool_doc("CREATED", false),
            members_doc(false),
            response("202 Accepted", ""),
            pool_doc("CREATED", dirty_pool),
            lb("CREATED", "package-1", !dirty_pool),
            members_doc(false),
        ]);
        let failure = rotating(&server, rotate_at)
            .add_pool_member(&RequestContext::new().0, add(false))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), expected, "dirty_pool={dirty_pool}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.error().has_identity(ErrorClass::NotSettled));
    }
}

#[tokio::test]
async fn child_write_ready_and_settlement_reads_recheck_parent_child_and_absence() {
    let server = Server::start(vec![
        lb("CREATED", "package-1", true),
        listener_doc("CREATED", false),
    ]);
    let failure = rotating(&server, 1)
        .update_listener(&RequestContext::new().0, update_listener_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

    let server = Server::start(vec![
        lb("CREATED", "package-1", true),
        policy_doc("CREATED", false),
    ]);
    let failure = rotating(&server, 1)
        .update_policy(&RequestContext::new().0, update_policy_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

    let server = Server::start(vec![
        lb("CREATED", "package-1", false),
        response("202 Accepted", r#"{"uuid":"policy-1"}"#),
        policy_doc("CREATED", true),
        lb("CREATED", "package-1", false),
    ]);
    let failure = rotating(&server, 3)
        .create_policy(&RequestContext::new().0, create_policy_input(false))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));

    let server = Server::start(vec![
        lb("CREATED", "package-1", false),
        listener_doc("CREATED", false),
        response("202 Accepted", ""),
        response("404 Not Found", format!(r#"{{"trace":"{LATE}"}}"#)),
        lb("CREATED", "package-1", false),
    ]);
    let failure = rotating(&server, 4)
        .delete_listener(
            &RequestContext::new().0,
            DeleteListenerInput {
                load_balancer_id: "lb-1".into(),
                listener_id: "listener-1".into(),
                no_wait: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 4);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
}
