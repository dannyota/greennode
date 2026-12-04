use super::*;
use crate::testing::{Product, with_write_loopback};
use crate::WriteDispatch;

fn fixture(server: &Server) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_static_token(Secret::new("toy-token"));
    let options = with_write_loopback(Product::Vlb, options, server);
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

#[tokio::test]
async fn load_balancer_delete_rejects_unverified_caller() {
    let server = Server::start(vec![response("200 OK", r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#)]);
    let (ctx, _) = RequestContext::new();
    let failure = fixture(&server).delete_load_balancer(&ctx, DeleteLoadBalancerInput {
        load_balancer_id: "lb-1".into(), no_wait: true,
    }).await.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn listener_delete_rejects_unverified_caller() {
    let server = Server::start(vec![response("200 OK", r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#)]);
    let (ctx, _) = RequestContext::new();
    let failure = fixture(&server).delete_listener(&ctx, DeleteListenerInput {
        load_balancer_id: "lb-1".into(), listener_id: "listener-1".into(), no_wait: true,
    }).await.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn pool_delete_rejects_unverified_caller() {
    let server = Server::start(vec![response("200 OK", r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#)]);
    let (ctx, _) = RequestContext::new();
    let failure = fixture(&server).delete_pool(&ctx, DeletePoolInput {
        load_balancer_id: "lb-1".into(), pool_id: "pool-1".into(), no_wait: true,
    }).await.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
}
