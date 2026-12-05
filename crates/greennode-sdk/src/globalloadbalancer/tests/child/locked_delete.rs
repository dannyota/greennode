use super::*;

#[tokio::test]
async fn child_deletes_reject_invalid_caller_before_any_glb_read() {
    for listener in [true, false] {
        let glb = Server::start(vec![]);
        let regional = Server::start(vec![]);
        let dashboard = Server::start(vec![response(
            "200 OK",
            r#"{"userId":"","accountId":0,"userType":"iam-user"}"#,
        )]);
        let options = ConfigOptions::default()
            .with_region("han-1".into())
            .with_static_token(Secret::new(TOKEN))
            .with_endpoint_overrides(EndpointOverrides {
                global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
                dashboard: Some(dashboard.origin.clone()),
                ..Default::default()
            });
        let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
        let options = with_write_loopback(Product::Vserver, options, &regional);
        let options = with_write_loopback(Product::Dashboard, options, &dashboard);
        let client = Client::new(&Config::new(options).unwrap());
        let ctx = RequestContext::new().0;
        if listener {
            assert!(
                client
                    .delete_listener(&ctx, DeleteListenerInput::new("glb-1", "listener-1"))
                    .await
                    .is_err()
            );
        } else {
            assert!(
                client
                    .delete_pool(&ctx, DeletePoolInput::new("glb-1", "pool-1"))
                    .await
                    .is_err()
            );
        }
        assert_eq!(dashboard.requests(), 1);
        assert_eq!(glb.requests(), 0);
        assert_eq!(regional.requests(), 0);
    }
}

#[tokio::test]
async fn child_deletes_probe_each_route_and_confirm() {
    let fixture = child_fixture();
    for listener in [true, false] {
        let mut replies = catalog(&fixture);
        if listener {
            replies.extend([ok(&fixture["listener"]), ok(&json!([fixture["listener"]]))]);
            replies.extend(chain(&fixture));
            replies.extend([
                response("202 Accepted", ""),
                empty(),
                Response::Http {
                    status: "404 Not Found".into(),
                    headers: vec![
                        ("Content-Type".into(), "application/json".into()),
                        ("Content-Length".into(), "61".into()),
                    ],
                    body: br#"{"code":"global_load_balancer_not_found","error":"not found"}"#
                        .to_vec(),
                },
                ok(&fixture["parent"]),
                ok(&json!([fixture["pool"]])),
                ok(&fixture["pool"]),
                ok(&json!([fixture["group"]])),
            ]);
        } else {
            replies.extend([
                ok(&json!([fixture["pool"]])),
                ok(&fixture["pool"]),
                empty(),
                ok(&json!([fixture["group"]])),
                ok(&fixture["group"]),
                response("202 Accepted", ""),
                empty(),
                Response::Http {
                    status: "404 Not Found".into(),
                    headers: vec![
                        ("Content-Type".into(), "application/json".into()),
                        ("Content-Length".into(), "61".into()),
                    ],
                    body: br#"{"code":"global_load_balancer_not_found","error":"not found"}"#
                        .to_vec(),
                },
                ok(&fixture["parent"]),
                empty(),
            ]);
        }
        let glb = Server::start(replies);
        let regional = Server::start(vec![]);
        let dashboard = Server::start(
            (0..8)
                .map(|_| {
                    response(
                        "200 OK",
                        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
                    )
                })
                .collect(),
        );
        let options = ConfigOptions::default()
            .with_region("han-1".into())
            .with_clock(std::sync::Arc::new(
                crate::testing::clock_advancing_on_sleep(
                    crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
                    std::time::Duration::from_secs(5),
                ),
            ))
            .with_project_id("project-1".into())
            .with_static_token(Secret::new(TOKEN))
            .with_endpoint_overrides(EndpointOverrides {
                global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
                dashboard: Some(dashboard.origin.clone()),
                ..Default::default()
            });
        let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
        let options = with_write_loopback(Product::Vserver, options, &regional);
        let options = with_write_loopback(Product::Dashboard, options, &dashboard);
        let client = Client::new(&Config::new(options).unwrap());
        let ctx = RequestContext::new().0;
        if listener {
            let result = client
                .delete_listener(&ctx, DeleteListenerInput::new("glb-1", "listener-1"))
                .await;
            assert!(
                result.is_ok(),
                "{:?}",
                result.err().and_then(|failure| failure
                    .error()
                    .api_error()
                    .map(|api| (api.operation().to_owned(), api.code().to_owned())))
            );
        } else {
            let result = client
                .delete_pool(&ctx, DeletePoolInput::new("glb-1", "pool-1"))
                .await;
            assert!(
                result.is_ok(),
                "class={:?} requests={} paths={:?}",
                result.err().map(|failure| failure.error().class()),
                glb.requests(),
                glb.heads()
                    .iter()
                    .map(|head| String::from_utf8_lossy(head)
                        .split_whitespace()
                        .take(2)
                        .collect::<Vec<_>>()
                        .join(" "))
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(dashboard.requests(), if listener { 7 } else { 6 });
        assert_eq!(glb.requests(), if listener { 16 } else { 13 });
        assert_eq!(regional.requests(), 0);
    }
}

#[tokio::test]
async fn child_delete_bearer_change_stops_before_mutation_or_confirmation() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Changing {
        count: AtomicUsize,
        at: usize,
    }
    impl crate::CredentialsProvider for Changing {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<crate::Token, Error>> + Send + 'a>,
        > {
            Box::pin(async move {
                let token = if self.count.fetch_add(1, Ordering::SeqCst) < self.at {
                    "toy-bearer-a"
                } else {
                    "toy-bearer-b"
                };
                Ok(crate::Token::new(Secret::new(token), None))
            })
        }
        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), Error>> + Send + 'a>>
        {
            Box::pin(async { Ok(()) })
        }
    }
    let fixture = child_fixture();
    for listener in [true, false] {
        for confirmation in [false, true] {
            let mut replies = catalog(&fixture);
            if listener {
                replies.extend([ok(&fixture["listener"]), ok(&json!([fixture["listener"]]))]);
                replies.extend(chain(&fixture));
            } else {
                replies.extend([
                    ok(&json!([fixture["pool"]])),
                    ok(&fixture["pool"]),
                    empty(),
                    ok(&json!([fixture["group"]])),
                    ok(&fixture["group"]),
                ]);
            }
            replies.extend([response("202 Accepted", ""), empty()]);
            let glb = Server::start(replies);
            let regional = Server::start(vec![]);
            let dashboard = Server::start(
                (0..8)
                    .map(|_| {
                        response(
                            "200 OK",
                            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
                        )
                    })
                    .collect(),
            );
            let at = match (listener, confirmation) {
                (true, false) => 16,
                (true, true) => 17,
                (false, false) => 14,
                (false, true) => 15,
            };
            let options = ConfigOptions::default()
                .with_region("han-1".into())
                .with_project_id("project-1".into())
                .with_credentials_provider(Arc::new(Changing {
                    count: AtomicUsize::new(0),
                    at,
                }))
                .with_endpoint_overrides(EndpointOverrides {
                    global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
                    dashboard: Some(dashboard.origin.clone()),
                    ..Default::default()
                });
            let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
            let options = with_write_loopback(Product::Vserver, options, &regional);
            let options = with_write_loopback(Product::Dashboard, options, &dashboard);
            let client = Client::new(&Config::new(options).unwrap());
            let ctx = RequestContext::new().0;
            let (class, dispatch) = if listener {
                let error = client
                    .delete_listener(&ctx, DeleteListenerInput::new("glb-1", "listener-1"))
                    .await
                    .unwrap_err();
                (error.error().class(), error.write_dispatch())
            } else {
                let error = client
                    .delete_pool(&ctx, DeletePoolInput::new("glb-1", "pool-1"))
                    .await
                    .unwrap_err();
                (error.error().class(), error.write_dispatch())
            };
            assert_eq!(
                class,
                if confirmation {
                    ErrorClass::NotSettled
                } else {
                    ErrorClass::Api
                }
            );
            assert_eq!(
                dispatch,
                if confirmation {
                    WriteDispatch::MayHaveBeenSent
                } else {
                    WriteDispatch::NotSent
                }
            );
            assert_eq!(
                glb.requests(),
                if listener {
                    9 + usize::from(confirmation)
                } else {
                    8 + usize::from(confirmation)
                }
            );
            assert_eq!(dashboard.requests(), if listener { 7 } else { 6 });
            assert_eq!(regional.requests(), 0);
        }
    }
}

#[tokio::test]
async fn child_deletes_only_unauthorized_send_is_not_replayed() {
    let fixture = child_fixture();
    for listener in [true, false] {
        let mut replies = catalog(&fixture);
        if listener {
            replies.extend([ok(&fixture["listener"]), ok(&json!([fixture["listener"]]))]);
            replies.extend(chain(&fixture));
        } else {
            replies.extend([
                ok(&json!([fixture["pool"]])),
                ok(&fixture["pool"]),
                empty(),
                ok(&json!([fixture["group"]])),
                ok(&fixture["group"]),
            ]);
        }
        replies.push(response("401 Unauthorized", "{}"));
        let glb = Server::start(replies);
        let regional = Server::start(vec![]);
        let dashboard = Server::start(
            (0..8)
                .map(|_| {
                    response(
                        "200 OK",
                        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
                    )
                })
                .collect(),
        );
        let options = ConfigOptions::default()
            .with_region("han-1".into())
            .with_project_id("project-1".into())
            .with_static_token(Secret::new(TOKEN))
            .with_endpoint_overrides(EndpointOverrides {
                global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
                dashboard: Some(dashboard.origin.clone()),
                ..Default::default()
            });
        let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
        let options = with_write_loopback(Product::Vserver, options, &regional);
        let options = with_write_loopback(Product::Dashboard, options, &dashboard);
        let client = Client::new(&Config::new(options).unwrap());
        let ctx = RequestContext::new().0;
        let class = if listener {
            client
                .delete_listener(&ctx, DeleteListenerInput::new("glb-1", "listener-1"))
                .await
                .unwrap_err()
                .error()
                .class()
        } else {
            client
                .delete_pool(&ctx, DeletePoolInput::new("glb-1", "pool-1"))
                .await
                .unwrap_err()
                .error()
                .class()
        };
        assert_eq!(class, ErrorClass::Auth);
        assert_eq!(glb.requests(), if listener { 10 } else { 9 });
        assert_eq!(dashboard.requests(), if listener { 7 } else { 6 });
    }
}

#[tokio::test]
async fn all_deletes_retry_a_preflight_unauthorized_probe_once() {
    use std::{future::Future, pin::Pin, sync::Arc};
    struct Refreshable;
    impl crate::CredentialsProvider for Refreshable {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<crate::Token, Error>> + Send + 'a>> {
            Box::pin(async { Ok(crate::Token::new(Secret::new("toy-bearer"), None)) })
        }
        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }
    for operation in 0..3 {
        let glb = Server::start(vec![]);
        let regional = Server::start(vec![]);
        let dashboard = Server::start(vec![
            response("401 Unauthorized", "{}"),
            response("401 Unauthorized", "{}"),
        ]);
        let options = ConfigOptions::default()
            .with_region("han-1".into())
            .with_project_id("project-1".into())
            .with_credentials_provider(Arc::new(Refreshable))
            .with_endpoint_overrides(EndpointOverrides {
                global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
                dashboard: Some(dashboard.origin.clone()),
                ..Default::default()
            });
        let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
        let options = with_write_loopback(Product::Vserver, options, &regional);
        let options = with_write_loopback(Product::Dashboard, options, &dashboard);
        let client = Client::new(&Config::new(options).unwrap());
        let ctx = RequestContext::new().0;
        let class = match operation {
            0 => client
                .delete_load_balancer(&ctx, DeleteLoadBalancerInput::new("glb-1"))
                .await
                .unwrap_err()
                .error()
                .class(),
            1 => client
                .delete_listener(&ctx, DeleteListenerInput::new("glb-1", "listener-1"))
                .await
                .unwrap_err()
                .error()
                .class(),
            _ => client
                .delete_pool(&ctx, DeletePoolInput::new("glb-1", "pool-1"))
                .await
                .unwrap_err()
                .error()
                .class(),
        };
        assert_eq!(class, ErrorClass::Auth);
        assert_eq!(dashboard.requests(), 2);
        assert_eq!(glb.requests(), 0);
        assert_eq!(regional.requests(), 0);
    }
}

#[tokio::test]
async fn listener_restarts_after_unauthorized_response_derived_guard() {
    use std::{future::Future, pin::Pin, sync::Arc};
    struct Refreshable;
    impl crate::CredentialsProvider for Refreshable {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<crate::Token, Error>> + Send + 'a>> {
            Box::pin(async { Ok(crate::Token::new(Secret::new("toy-bearer"), None)) })
        }
        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }
    let fixture = child_fixture();
    let mut replies = catalog(&fixture);
    replies.extend([
        ok(&fixture["listener"]),
        ok(&json!([fixture["listener"]])),
        ok(&json!([fixture["pool"]])),
        ok(&fixture["pool"]),
        response("401 Unauthorized", "{}"),
    ]);
    let glb = Server::start(replies);
    let regional = Server::start(vec![]);
    let mut probes: Vec<_> = (0..6)
        .map(|_| {
            response(
                "200 OK",
                r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
            )
        })
        .collect();
    probes.push(response(
        "200 OK",
        r#"{"userId":"","accountId":0,"userType":"iam-user"}"#,
    ));
    let dashboard = Server::start(probes);
    let options = ConfigOptions::default()
        .with_region("han-1".into())
        .with_project_id("project-1".into())
        .with_credentials_provider(Arc::new(Refreshable))
        .with_endpoint_overrides(EndpointOverrides {
            global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
            dashboard: Some(dashboard.origin.clone()),
            ..Default::default()
        });
    let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
    let options = with_write_loopback(Product::Vserver, options, &regional);
    let options = with_write_loopback(Product::Dashboard, options, &dashboard);
    let client = Client::new(&Config::new(options).unwrap());
    let failure = client
        .delete_listener(
            &RequestContext::new().0,
            DeleteListenerInput::new("glb-1", "listener-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(glb.requests(), 8);
    assert_eq!(dashboard.requests(), 7);
    assert_eq!(regional.requests(), 0);
}
