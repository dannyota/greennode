use super::*;

#[tokio::test]
async fn delete_parent_bearer_change_stops_before_mutation_or_confirmation() {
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
    for confirmation in [false, true] {
        let glb = Server::start(vec![
            response("200 OK", DETAIL),
            response("202 Accepted", ""),
            response("404 Not Found", "{}"),
        ]);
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
            .with_credentials_provider(Arc::new(Changing {
                count: AtomicUsize::new(0),
                at: if confirmation { 4 } else { 3 },
            }))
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
            error.error().class(),
            if confirmation {
                ErrorClass::NotSettled
            } else {
                ErrorClass::Api
            }
        );
        assert_eq!(
            error.write_dispatch(),
            if confirmation {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotSent
            }
        );
        assert_eq!(glb.requests(), if confirmation { 2 } else { 1 });
        assert_eq!(dashboard.requests(), 2);
    }
}

#[tokio::test]
async fn parent_delete_only_unauthorized_send_is_not_replayed() {
    let glb = Server::start(vec![
        response("200 OK", DETAIL),
        response("401 Unauthorized", "{}"),
    ]);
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
    let failure = client
        .delete_load_balancer(&RequestContext::new().0, DeleteLoadBalancerInput::new(GLB))
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Auth);
    assert_eq!(glb.requests(), 2);
    assert_eq!(dashboard.requests(), 2);
}
