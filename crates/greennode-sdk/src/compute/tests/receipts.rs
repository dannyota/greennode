use super::*;

struct ReceiptBearer(std::sync::atomic::AtomicUsize, usize, &'static str);

impl crate::CredentialsProvider for ReceiptBearer {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<crate::Token, crate::Error>> + Send + 'a>,
    > {
        let token = if self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= self.1 {
            self.2
        } else {
            "initial-receipt-bearer"
        };
        Box::pin(async move { Ok(crate::Token::new(Secret::new(token), None)) })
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

pub(super) fn receipt_client(server: &TestServer, rotates_at: usize) -> Client {
    catalogue_receipt_client(server, rotates_at, "later-receipt-bearer")
}

fn catalogue_receipt_client(
    server: &TestServer,
    rotates_at: usize,
    marker: &'static str,
) -> Client {
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_project_id("project-1".into())
            .with_credentials_provider(std::sync::Arc::new(ReceiptBearer(
                0.into(),
                rotates_at,
                marker,
            )))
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

#[tokio::test]
async fn catalogue_rechecks_platform_key_as_a_route_identifier() {
    for (unused, attempts) in [("pre6A6B6Cpost", 2), ("unused", 4)] {
        let platforms =
            format!(r#"[{{"key":"{unused}","value":"Unused"}},{{"key":"cpu","value":"CPU"}}]"#);
        let server = TestServer::start(vec![
            response(include_str!(
                "../../../tests/fixtures/compute/price-zones.json"
            )),
            response(&platforms),
            response(include_str!(
                "../../../tests/fixtures/compute/price-families.json"
            )),
            response(include_str!(
                "../../../tests/fixtures/compute/price-flavors.json"
            )),
        ]);
        let (ctx, _) = RequestContext::new();
        let result = catalogue_receipt_client(&server, 2, "jkl")
            .list_flavor_prices(&ctx, ListFlavorPricesInput::default())
            .await;
        assert_eq!(result.is_ok(), attempts == 4);
        assert_eq!(server.requests(), attempts);
    }
}

#[tokio::test]
async fn credential_exhaustion_screens_sdk_error_fields_and_formatters() {
    for canary in [
        "InvalidResponse",
        "credential observation failed",
        "compute.GetServer",
        "greennode: Api",
        "Error {",
    ] {
        let server = TestServer::start(vec![]);
        let client = client_with_token(&server, canary);
        let (ctx, _) = RequestContext::new();
        let failure = crate::wire::product::exit::credential_limit_fixture(
            0,
            Box::pin(client.get_server(&ctx, GetServerInput::new("server-1"))),
        )
        .await
        .unwrap_err();
        let error = failure.error();
        let api = error.api_error().unwrap();
        assert!(error.is_credential_exhaustion());
        assert_eq!(error.class(), ErrorClass::Api);
        for text in [
            api.operation().to_owned(),
            api.code().to_owned(),
            api.message().to_owned(),
            api.to_string(),
            error.to_string(),
            format!("{api:?}"),
            format!("{error:#?}"),
            format!("{failure:?}"),
            format!("{failure:#?}"),
        ] {
            assert!(!text.contains(canary));
        }
        assert_eq!(server.requests(), 0);
    }
}

#[tokio::test]
async fn credential_exhaustion_keeps_the_sdk_public_operation() {
    let server = TestServer::start(vec![]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let failure = crate::wire::product::exit::credential_limit_fixture(
        0,
        Box::pin(client.get_server(&ctx, GetServerInput::new("server-1"))),
    )
    .await
    .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.operation(), "compute.GetServer");
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn credential_exhaustion_names_list_servers() {
    let server = TestServer::start(vec![]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let failure = crate::wire::product::exit::credential_limit_fixture(
        0,
        Box::pin(client.list_servers(&ctx, ListServersInput::default())),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 0);
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotAWrite);
    assert!(failure.error().is_credential_exhaustion());
    assert!(failure.partial().is_none());
    assert_eq!(
        failure.error().api_error().unwrap().operation(),
        "compute.ListServers"
    );
}
