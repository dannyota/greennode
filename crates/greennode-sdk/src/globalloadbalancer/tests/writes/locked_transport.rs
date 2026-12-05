use super::*;

#[tokio::test]
async fn parent_delete_refuses_redirects_on_every_locked_stage() {
    for stage in 0..3 {
        let foreign = Server::start(vec![]);
        let redirect = || Response::Http {
            status: "302 Found".into(),
            headers: vec![
                ("Location".into(), foreign.origin.clone()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        };
        let mut replies = Vec::new();
        if stage == 0 {
            replies.push(redirect());
        } else {
            replies.push(response("200 OK", DETAIL));
        }
        if stage == 1 {
            replies.push(redirect());
        } else if stage == 2 {
            replies.push(response("202 Accepted", ""));
            replies.push(redirect());
        }
        let glb = Server::start(replies);
        let dashboard = Server::start(
            (0..2)
                .map(|_| {
                    response(
                        "200 OK",
                        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
                    )
                })
                .collect(),
        );
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new(TOKEN))
            .with_endpoint_overrides(EndpointOverrides {
                global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
                dashboard: Some(dashboard.origin.clone()),
                ..Default::default()
            });
        let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
        let options = with_write_loopback(Product::Dashboard, options, &dashboard);
        let client = Client::new(&Config::new(options).unwrap());
        let error = client
            .delete_load_balancer(&RequestContext::new().0, DeleteLoadBalancerInput::new(GLB))
            .await
            .unwrap_err();
        assert_eq!(
            error.write_dispatch(),
            if stage == 0 {
                WriteDispatch::NotSent
            } else {
                WriteDispatch::MayHaveBeenSent
            }
        );
        if stage > 0 {
            assert_eq!(error.error().class(), ErrorClass::NotSettled);
        }
        assert_eq!(glb.requests(), stage + 1);
        assert_eq!(dashboard.requests(), if stage == 0 { 1 } else { 2 });
        assert_eq!(foreign.requests(), 0);
    }
}

#[tokio::test]
async fn parent_delete_never_sends_cookies_from_probes() {
    let glb = Server::start(vec![
        response("200 OK", DETAIL),
        response("202 Accepted", ""),
        response("404 Not Found", "{}"),
    ]);
    let caller = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    let dashboard = Server::start(
        (0..2)
            .map(|_| Response::Http {
                status: "200 OK".into(),
                headers: vec![
                    ("Set-Cookie".into(), "toy-cookie=toy-value; Path=/".into()),
                    ("Content-Length".into(), caller.len().to_string()),
                ],
                body: caller.as_bytes().to_vec(),
            })
            .collect(),
    );
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new(TOKEN))
        .with_endpoint_overrides(EndpointOverrides {
            global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
            dashboard: Some(dashboard.origin.clone()),
            ..Default::default()
        });
    let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
    let options = with_write_loopback(Product::Dashboard, options, &dashboard);
    let client = Client::new(&Config::new(options).unwrap());
    assert!(
        client
            .delete_load_balancer(&RequestContext::new().0, DeleteLoadBalancerInput::new(GLB))
            .await
            .is_ok()
    );
    assert_eq!(glb.requests(), 3);
    assert_eq!(dashboard.requests(), 2);
    for head in glb.heads().into_iter().chain(dashboard.heads()) {
        assert!(!crate::go_text::go_lower(&String::from_utf8_lossy(&head)).contains("\r\ncookie:"));
    }
}

#[tokio::test]
async fn parent_delete_screens_identifier_before_identity_probe() {
    let glb = Server::start(vec![]);
    let dashboard = Server::start(vec![response(
        "200 OK",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
    )]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new(TOKEN))
        .with_endpoint_overrides(EndpointOverrides {
            global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
            dashboard: Some(dashboard.origin.clone()),
            ..Default::default()
        });
    let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
    let options = with_write_loopback(Product::Dashboard, options, &dashboard);
    let client = Client::new(&Config::new(options).unwrap());
    let failure = client
        .delete_load_balancer(
            &RequestContext::new().0,
            DeleteLoadBalancerInput::new(TOKEN),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(dashboard.requests(), 0);
    assert_eq!(glb.requests(), 0);
}

#[tokio::test]
async fn parent_delete_screens_provider_bearer_before_identity_probe() {
    use std::{future::Future, pin::Pin, sync::Arc};
    struct Provider;
    impl crate::CredentialsProvider for Provider {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<crate::Token, Error>> + Send + 'a>> {
            Box::pin(async { Ok(crate::Token::new(Secret::new(TOKEN), None)) })
        }
        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }
    let glb = Server::start(vec![]);
    let dashboard = Server::start(vec![response(
        "200 OK",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
    )]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(Provider))
        .with_endpoint_overrides(EndpointOverrides {
            global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
            dashboard: Some(dashboard.origin.clone()),
            ..Default::default()
        });
    let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
    let options = with_write_loopback(Product::Dashboard, options, &dashboard);
    let client = Client::new(&Config::new(options).unwrap());
    let failure = client
        .delete_load_balancer(
            &RequestContext::new().0,
            DeleteLoadBalancerInput::new(TOKEN),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(dashboard.requests(), 0);
    assert_eq!(glb.requests(), 0);
}

#[tokio::test]
async fn parent_delete_screens_url_before_identity_probe() {
    let glb = Server::start(vec![]);
    let dashboard = Server::start(vec![response(
        "200 OK",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
    )]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("global-load-balancers"))
        .with_endpoint_overrides(EndpointOverrides {
            global_load_balancer: Some(format!("{}/glb-controller/", glb.origin)),
            dashboard: Some(dashboard.origin.clone()),
            ..Default::default()
        });
    let options = with_write_loopback(Product::GlobalLoadBalancer, options, &glb);
    let options = with_write_loopback(Product::Dashboard, options, &dashboard);
    let client = Client::new(&Config::new(options).unwrap());
    let failure = client
        .delete_load_balancer(&RequestContext::new().0, DeleteLoadBalancerInput::new(GLB))
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(dashboard.requests(), 0);
    assert_eq!(glb.requests(), 0);
}
