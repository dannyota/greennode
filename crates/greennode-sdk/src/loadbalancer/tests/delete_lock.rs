use super::*;
use crate::WriteDispatch;
use crate::testing::{Product, with_write_loopback};

fn fixture(server: &Server) -> Client {
    fixture_for_project(server, true)
}

fn fixture_for_project(server: &Server, configured: bool) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-token"));
    let options = if configured {
        options.with_project_id("project-1".into())
    } else {
        options
    };
    let options = with_write_loopback(Product::Vlb, options, server);
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

async fn delete_with_project_bootstrap(configured: bool) {
    let caller = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    let projects = r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#;
    let server = Server::start(vec![
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", caller),
        response("200 OK", projects),
        response(
            "200 OK",
            r#"{"data":{"uuid":"lb-1","progressStatus":"CREATED"}}"#,
        ),
        response("200 OK", caller),
        response("200 OK", projects),
        response("202 Accepted", ""),
    ]);
    let (ctx, _) = RequestContext::new();
    let result = fixture_for_project(&server, configured)
        .delete_load_balancer(
            &ctx,
            DeleteLoadBalancerInput {
                load_balancer_id: "lb-1".into(),
                no_wait: true,
            },
        )
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 8);
    let heads = server.heads();
    assert!(heads[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    assert!(heads[1].starts_with(b"GET /v1/projects "));
    assert!(heads[2].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    assert!(heads[3].starts_with(b"GET /v1/projects "));
    assert!(heads[4].starts_with(b"GET /v2/project-1/loadBalancers/lb-1 "));
    assert!(heads[7].starts_with(b"DELETE /v2/project-1/loadBalancers/lb-1 "));
}

#[tokio::test]
async fn load_balancer_delete_bootstraps_configured_project() {
    delete_with_project_bootstrap(true).await;
}

#[tokio::test]
async fn load_balancer_delete_bootstraps_discovered_project() {
    delete_with_project_bootstrap(false).await;
}

async fn child_delete_follows_decision_route_probe_order(pool: bool) {
    let caller = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    let projects = r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#;
    let mut replies = vec![
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", caller),
        response("200 OK", projects),
        response(
            "200 OK",
            r#"{"data":{"uuid":"lb-1","progressStatus":"CREATED"}}"#,
        ),
        response("200 OK", caller),
        response("200 OK", projects),
        response(
            "200 OK",
            if pool {
                r#"{"data":{"uuid":"pool-1","progressStatus":"CREATED"}}"#
            } else {
                r#"{"data":{"uuid":"listener-1","progressStatus":"CREATED"}}"#
            },
        ),
    ];
    if pool {
        replies.extend([
            response("200 OK", caller),
            response("200 OK", projects),
            response("200 OK", r#"{"data":[]}"#),
        ]);
    }
    replies.extend([
        response("200 OK", caller),
        response("200 OK", projects),
        response("202 Accepted", ""),
    ]);
    let server = Server::start(replies);
    let (ctx, _) = RequestContext::new();
    let client = fixture(&server);
    let result = if pool {
        client
            .delete_pool(
                &ctx,
                DeletePoolInput {
                    load_balancer_id: "lb-1".into(),
                    pool_id: "pool-1".into(),
                    no_wait: true,
                },
            )
            .await
            .map(|_| ())
            .map_err(|e| e.error().class())
    } else {
        client
            .delete_listener(
                &ctx,
                DeleteListenerInput {
                    load_balancer_id: "lb-1".into(),
                    listener_id: "listener-1".into(),
                    no_wait: true,
                },
            )
            .await
            .map(|_| ())
            .map_err(|e| e.error().class())
    };
    assert_eq!(result, Ok(()));
    assert_eq!(server.requests(), if pool { 14 } else { 11 });
    let heads = server.heads();
    for index in [0, 2, 5] {
        assert!(heads[index].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
        assert!(heads[index + 1].starts_with(b"GET /v1/projects "));
    }
    assert!(heads[4].starts_with(b"GET /v2/project-1/loadBalancers/lb-1 "));
    let (resource, write_index) = if pool {
        assert!(heads[7].starts_with(b"GET /v2/project-1/loadBalancers/lb-1/pools/pool-1 "));
        assert!(heads[10].starts_with(b"GET /v2/project-1/loadBalancers/lb-1/listeners "));
        ("pools/pool-1", 13)
    } else {
        assert!(
            heads[7].starts_with(b"GET /v2/project-1/loadBalancers/lb-1/listeners/listener-1 ")
        );
        ("listeners/listener-1", 10)
    };
    assert!(heads[write_index - 2].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    assert!(heads[write_index - 1].starts_with(b"GET /v1/projects "));
    assert!(
        heads[write_index]
            .starts_with(format!("DELETE /v2/project-1/loadBalancers/lb-1/{resource} ").as_bytes())
    );
}

#[tokio::test]
async fn listener_delete_follows_decision_route_probe_order() {
    child_delete_follows_decision_route_probe_order(false).await;
}

#[tokio::test]
async fn pool_delete_follows_decision_route_probe_order() {
    child_delete_follows_decision_route_probe_order(true).await;
}

struct ChangingBearer(std::sync::atomic::AtomicUsize);

impl crate::CredentialsProvider for ChangingBearer {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<crate::Token, crate::Error>> + Send + 'a>,
    > {
        Box::pin(async move {
            let index = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(crate::Token::new(
                Secret::new(if index < 14 {
                    "toy-first"
                } else {
                    "toy-second"
                }),
                None,
            ))
        })
    }
    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), crate::Error>> + Send + 'a>>
    {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn busy_pool_retry_refuses_changed_bearer() {
    let caller = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    let projects = r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#;
    let parent = r#"{"data":{"uuid":"lb-1","progressStatus":"CREATED"}}"#;
    let pool = r#"{"data":{"uuid":"pool-1","progressStatus":"CREATED"}}"#;
    let server = Server::start(vec![
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", parent),
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", pool),
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", r#"{"data":[]}"#),
        response("200 OK", caller),
        response("200 OK", projects),
        response(
            "409 Conflict",
            r#"{"message":"pool id pool-1 is updating"}"#,
        ),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_credentials_provider(std::sync::Arc::new(ChangingBearer(
            std::sync::atomic::AtomicUsize::new(0),
        )));
    let options = with_write_loopback(Product::Vlb, options, &server);
    let options = with_write_loopback(Product::Vserver, options, &server);
    let options = with_write_loopback(Product::Dashboard, options, &server);
    let result = Client::new(&Config::new(options).unwrap())
        .delete_pool(
            &RequestContext::new().0,
            DeletePoolInput {
                load_balancer_id: "lb-1".into(),
                pool_id: "pool-1".into(),
                no_wait: true,
            },
        )
        .await;
    let failure = result.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 14);
}

#[tokio::test]
async fn busy_pool_retry_reuses_probe_cache_and_rereads_guards() {
    let caller = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    let projects = r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#;
    let parent = r#"{"data":{"uuid":"lb-1","progressStatus":"CREATED"}}"#;
    let pool = r#"{"data":{"uuid":"pool-1","progressStatus":"CREATED"}}"#;
    let list = r#"{"data":[]}"#;
    let server = Server::start(vec![
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", parent),
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", pool),
        response("200 OK", caller),
        response("200 OK", projects),
        response("200 OK", list),
        response("200 OK", caller),
        response("200 OK", projects),
        response(
            "409 Conflict",
            r#"{"message":"pool id pool-1 is updating"}"#,
        ),
        response("200 OK", parent),
        response("200 OK", pool),
        response("200 OK", list),
        response("202 Accepted", ""),
    ]);
    let result = fixture(&server)
        .delete_pool(
            &RequestContext::new().0,
            DeletePoolInput {
                load_balancer_id: "lb-1".into(),
                pool_id: "pool-1".into(),
                no_wait: true,
            },
        )
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 18);
    let heads = server.heads();
    assert!(heads[14].starts_with(b"GET /v2/project-1/loadBalancers/lb-1 "));
    assert!(heads[15].starts_with(b"GET /v2/project-1/loadBalancers/lb-1/pools/pool-1 "));
    assert!(heads[16].starts_with(b"GET /v2/project-1/loadBalancers/lb-1/listeners "));
    assert!(heads[17].starts_with(b"DELETE /v2/project-1/loadBalancers/lb-1/pools/pool-1 "));
}

#[tokio::test]
async fn load_balancer_delete_rejects_unverified_caller() {
    let server = Server::start(vec![response(
        "200 OK",
        r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#,
    )]);
    let (ctx, _) = RequestContext::new();
    let failure = fixture(&server)
        .delete_load_balancer(
            &ctx,
            DeleteLoadBalancerInput {
                load_balancer_id: "lb-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn listener_delete_rejects_unverified_caller() {
    let server = Server::start(vec![response(
        "200 OK",
        r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#,
    )]);
    let (ctx, _) = RequestContext::new();
    let failure = fixture(&server)
        .delete_listener(
            &ctx,
            DeleteListenerInput {
                load_balancer_id: "lb-1".into(),
                listener_id: "listener-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn pool_delete_rejects_unverified_caller() {
    let server = Server::start(vec![response(
        "200 OK",
        r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#,
    )]);
    let (ctx, _) = RequestContext::new();
    let failure = fixture(&server)
        .delete_pool(
            &ctx,
            DeletePoolInput {
                load_balancer_id: "lb-1".into(),
                pool_id: "pool-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
}
