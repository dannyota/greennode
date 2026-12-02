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
async fn server_groups_recheck_all_offset_sources() {
    inventory_sources(false).await;
}

#[tokio::test]
async fn server_security_groups_recheck_completeness_sources() {
    inventory_sources(true).await;
}

async fn inventory_sources(security_groups: bool) {
    for (dirty_page, requests) in [(1, 2), (2, 2), (0, 3)] {
        let replies =
            ["z", "a", "m"]
                .into_iter()
                .enumerate()
                .map(|(index, id)| {
                    let page = index + 1;
                    let mut row = serde_json::json!({"uuid": format!("parent-{id}")});
                    let members = if security_groups {
                        "secGroups"
                    } else {
                        "servers"
                    };
                    row[members] = serde_json::json!([{"uuid": format!("member-{id}")}]);
                    if page == dirty_page {
                        row["unused"] = serde_json::json!("later-receipt-bearer");
                    }
                    response(&serde_json::json!({
                "listData":[row], "page":page, "pageSize":1, "totalPage":3, "totalItem":3,
            }).to_string())
                })
                .collect();
        let server = TestServer::start(replies);
        let client = receipt_client(&server, 2);
        let (ctx, _) = RequestContext::new();
        let result =
            crate::testing::flow_check_scope("compute aggregate page chain", &[], None, async {
                if security_groups {
                    client
                        .list_server_security_groups(&ctx, ListServerSecurityGroupsInput::default())
                        .await
                        .map(|output| {
                            output
                                .items
                                .into_iter()
                                .map(|row| row.uuid)
                                .collect::<Vec<_>>()
                        })
                        .map_err(|failure| failure.partial().is_none())
                } else {
                    client
                        .list_server_group_members(&ctx, ListServerGroupMembersInput::default())
                        .await
                        .map(|output| {
                            output
                                .items
                                .into_iter()
                                .map(|row| row.uuid)
                                .collect::<Vec<_>>()
                        })
                        .map_err(|failure| failure.partial().is_none())
                }
            })
            .await;
        assert_eq!(server.requests(), requests, "dirty page {dirty_page}");
        for (index, head) in server.heads().iter().enumerate() {
            let route = if security_groups {
                format!("GET /v2/project-1/servers?page={}&size=10000 ", index + 1)
            } else {
                format!("GET /v2/project-1/serverGroups?limit=10000&name=&offset={index} ")
            };
            assert!(head.starts_with(route.as_bytes()));
        }
        if dirty_page == 0 {
            assert_eq!(
                result,
                Ok(["member-z", "member-a", "member-m"]
                    .map(str::to_owned)
                    .into())
            );
        } else {
            assert_eq!(result, Err(true));
        }
    }
}

#[tokio::test]
async fn flavor_fanout_rechecks_zone_source() {
    for (note, rotates_at, requests) in [
        ("later-receipt-bearer", 1, 1),
        ("later-receipt-bearer", 2, 2),
        ("ordinary", 2, 3),
    ] {
        let server = TestServer::start(vec![
            response(&format!(
                r#"{{"flavorZones":[{{"id":"flavor-zone-z","zoneId":"zone-1","unused":"{note}"}},{{"id":"flavor-zone-a","zoneId":"zone-1"}}]}}"#
            )),
            response(r#"{"flavors":[{"id":"flavor-z"}]}"#),
            response(r#"{"flavors":[{"id":"flavor-a"}]}"#),
        ]);
        let client = receipt_client(&server, rotates_at);
        let (ctx, _) = RequestContext::new();
        let result = crate::testing::flow_check_scope(
            "compute flavor fan-out",
            &[],
            None,
            client.list_flavors(
                &ctx,
                ListFlavorsInput {
                    zone_id: "zone-1".into(),
                    ..Default::default()
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), requests);
        if requests == 3 {
            let rows = result.unwrap().items;
            assert_eq!(
                rows.iter()
                    .map(|row| row.flavor_zone_id.as_str())
                    .collect::<Vec<_>>(),
                ["flavor-zone-z", "flavor-zone-a"]
            );
        } else {
            assert!(result.unwrap_err().partial().is_none());
        }
    }
}

#[tokio::test]
async fn flavor_fanout_ledger_ignores_unknown_fields() {
    let server = TestServer::start(vec![
        response(
            r#"{"flavorZones":[{"id":"flavor-zone-z","zoneId":"zone-1"},{"id":"flavor-zone-a","zoneId":"zone-1"}]}"#,
        ),
        response(r#"{"flavors":[{"id":"flavor-z","ignored":"project-1"}]}"#),
        response(r#"{"flavors":[{"id":"flavor-a"}]}"#),
    ]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let result = crate::testing::flow_check_scope(
        "compute flavor projection",
        &[],
        None,
        client.list_flavors(
            &ctx,
            ListFlavorsInput {
                zone_id: "zone-1".into(),
                ..Default::default()
            },
        ),
    )
    .await;
    assert_eq!(server.requests(), 3);
    assert_eq!(result.unwrap().items.len(), 2);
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
