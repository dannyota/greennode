use super::*;
use crate::globalloadbalancer::write::{Write, guard_operation, write_operation};
use crate::wire::product::{evidence::Evidence, operation::RefusedGuard};
use crate::{Clock, CredentialsProvider, TestClock, Token};
use std::future::{Future, ready};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::time::Instant;

const LATE: &str = "late-glb-source-canary";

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
        if !delay.is_zero() && delay <= Duration::from_secs(5) {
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
            TOKEN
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

fn rotating_client(server: &Server, after: usize) -> Client {
    let options = with_write_loopback(
        Product::GlobalLoadBalancer,
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_clock(Arc::new(PollClock(TestClock::new(
                time::OffsetDateTime::UNIX_EPOCH,
            ))))
            .with_credentials_provider(Arc::new(RotateAfter {
                calls: AtomicUsize::new(0),
                after,
                late: LATE,
            }))
            .with_endpoint_overrides(EndpointOverrides {
                global_load_balancer: Some(format!("{}/glb-controller/", server.origin)),
                ..Default::default()
            }),
        server,
    );
    Client::new(&Config::new(options).unwrap())
}

fn detail_with(status: &str, note: Option<&str>) -> String {
    let mut body = json!({
        "id": GLB,
        "type": "Layer 4",
        "name": "demo",
        "package": "pkg-1",
        "status": status,
    });
    if let Some(note) = note {
        body["note"] = json!(note);
    }
    body.to_string()
}

fn accepted_with(description: Option<&str>) -> String {
    let mut lb = json!({"id": GLB});
    if let Some(description) = description {
        lb["description"] = json!(description);
    }
    json!({"globalLoadBalancer": lb}).to_string()
}

#[tokio::test]
async fn create_load_balancer_confirmation_rechecks_acknowledgement() {
    let server = Server::start(vec![
        response("202 Accepted", accepted_with(Some(LATE))),
        response("200 OK", DETAIL),
    ]);
    let failure = rotating_client(&server, 1)
        .create_load_balancer(
            &RequestContext::new().0,
            CreateLoadBalancerInput::new("demo", "pkg-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert!(failure.partial().is_none());
    assert!(!format!("{failure:?}").contains(LATE));
}

#[tokio::test]
async fn create_load_balancer_settlement_rechecks_acknowledgement_and_continuation_independently() {
    for dirty_ack in [true, false] {
        let accept = accepted_with(dirty_ack.then_some(LATE));
        let poll_one = detail_with("CREATING", (!dirty_ack).then_some(LATE));
        let server = Server::start(vec![
            response("202 Accepted", accept),
            response("200 OK", poll_one),
            response("200 OK", DETAIL),
        ]);
        let failure = rotating_client(&server, 2)
            .create_load_balancer(
                &RequestContext::new().0,
                CreateLoadBalancerInput::new("demo", "pkg-1"),
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "dirty_ack={dirty_ack}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.error().has_identity(ErrorClass::NotSettled));
        if dirty_ack {
            assert!(failure.partial().is_none());
        }
        assert!(!format!("{failure:?}").contains(LATE));
    }
}

#[tokio::test]
async fn create_load_balancer_settlement_retires_superseded_poll_receipts() {
    let server = Server::start(vec![
        response("202 Accepted", ACCEPTED),
        response("200 OK", detail_with("CREATING", Some(LATE))),
        response("200 OK", detail_with("PROVISIONING", None)),
        response("200 OK", DETAIL),
    ]);
    let output = rotating_client(&server, 3)
        .create_load_balancer(
            &RequestContext::new().0,
            CreateLoadBalancerInput::new("demo", "pkg-1"),
        )
        .await
        .unwrap();
    assert_eq!(server.requests(), 4);
    assert_eq!(output.load_balancer.id, GLB);
    assert_eq!(output.load_balancer.status, "ACTIVE");
}

#[tokio::test]
async fn delete_load_balancer_rechecks_preflight_before_delete() {
    let server = Server::start(vec![
        response("200 OK", detail_with("ACTIVE", Some(LATE))),
        response("202 Accepted", ""),
        response("404 Not Found", "{}"),
    ]);
    let failure = rotating_client(&server, 1)
        .delete_load_balancer(&RequestContext::new().0, DeleteLoadBalancerInput::new(GLB))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().detail::<RefusedGuard>().is_some());
    assert!(!format!("{failure:?}").contains(LATE));
}

#[tokio::test]
async fn delete_load_balancer_settlement_is_independent_of_preflight_and_rechecks_continuation() {
    let independent = Server::start(vec![
        response("200 OK", detail_with("ACTIVE", Some(LATE))),
        response("202 Accepted", ""),
        response("404 Not Found", "{}"),
    ]);
    let output = rotating_client(&independent, 2)
        .delete_load_balancer(&RequestContext::new().0, DeleteLoadBalancerInput::new(GLB))
        .await
        .unwrap();
    assert_eq!(independent.requests(), 3);
    assert!(output.deleted);

    let continuation = Server::start(vec![
        response("200 OK", DETAIL),
        response("202 Accepted", ""),
        response("200 OK", detail_with("DELETING", Some(LATE))),
        response("404 Not Found", "{}"),
    ]);
    let failure = rotating_client(&continuation, 3)
        .delete_load_balancer(&RequestContext::new().0, DeleteLoadBalancerInput::new(GLB))
        .await
        .unwrap_err();
    assert_eq!(continuation.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert!(!format!("{failure:?}").contains(LATE));
}

#[tokio::test]
async fn delete_load_balancer_settlement_retires_superseded_poll_receipts() {
    let server = Server::start(vec![
        response("200 OK", DETAIL),
        response("202 Accepted", ""),
        response("200 OK", detail_with("DELETING", Some(LATE))),
        response("200 OK", detail_with("DELETING", None)),
        response("404 Not Found", "{}"),
    ]);
    let output = rotating_client(&server, 4)
        .delete_load_balancer(&RequestContext::new().0, DeleteLoadBalancerInput::new(GLB))
        .await
        .unwrap();
    assert_eq!(server.requests(), 5);
    assert!(output.deleted);
}

#[tokio::test]
async fn empty_declaration_glb_write_is_not_blocked_by_unrelated_dirty_receipt() {
    let server = Server::start(vec![
        response("200 OK", detail_with("ACTIVE", Some(LATE))),
        response("202 Accepted", ACCEPTED),
    ]);
    let client = rotating_client(&server, 1);
    let mut write = Write {
        client: &client,
        id: "globalloadbalancer.CreateLoadBalancer",
        evidence: Evidence::for_write(),
    };
    let ctx = RequestContext::new().0;
    let base = client.session.endpoints().global_load_balancer.as_ref();
    let unrelated = guard_operation("test.unrelatedGlbRead", "v1/global-load-balancers/{}");
    let reply = write
        .request_on_with_options(
            &ctx,
            &unrelated,
            (base, &[GLB], None),
            &Options::with_sources(&SourceSet::default()),
        )
        .await
        .unwrap();
    reply.decode_accepted_projection(|_| Ok(())).unwrap();
    let body = json!({
        "name": "demo",
        "package": "pkg-1",
        "paymentFlow": "automated",
        "type": "Layer 4",
    });
    let op = write_operation(
        "globalloadbalancer.CreateLoadBalancer",
        "v1/global-load-balancers",
        http::Method::POST,
    );
    let no_sources = SourceSet::default();
    let reply = write
        .request(&ctx, &op, &[], Some(&body), &no_sources)
        .await
        .unwrap();
    assert_eq!(reply.status, http::StatusCode::ACCEPTED);
    assert_eq!(server.requests(), 2);
}
