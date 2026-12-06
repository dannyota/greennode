mod pricing;
mod projections;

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
            .with_clock(crate::testing::retry_clock())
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
            crate::testing::flow_check_scope("compute aggregate page chain", None, async {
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

#[tokio::test]
async fn delete_preflight_rechecks_volume_inventory_before_delete() {
    for (note, expected_requests) in [("ordinary", 5), ("later-receipt-bearer", 2)] {
        let inventory =
            format!(r#"[{{"uuid":"volume-boot"}},{{"uuid":"volume-kept","note":"{note}"}}]"#);
        let server = locked_server(vec![
            response(r#"{"data":{"uuid":"server-1","bootVolumeId":"volume-boot"}}"#),
            response(&inventory),
            http("202 Accepted", ""),
            http(
                "404 Not Found",
                r#"{"message":"The server server-1 was not found in the requested project inventory"}"#,
            ),
            response(r#"{"data":{"uuid":"volume-kept","status":"AVAILABLE"}}"#),
        ]);
        let client = locked_receipt_client(&server, if note == "ordinary" { 99 } else { 4 });
        let (ctx, _) = RequestContext::new();
        let result = crate::testing::flow_check_scope(
            "compute delete settlement",
            None,
            client.delete_server(
                &ctx,
                DeleteServerInput {
                    server_id: "server-1".into(),
                    ..Default::default()
                },
            ),
        )
        .await;
        let expected_requests = if expected_requests == 2 {
            4
        } else if expected_requests == 5 {
            11
        } else {
            expected_requests + 4
        };
        assert_locked_delete_requests(&server, expected_requests);
        let heads = server.heads();
        assert!(heads[2].starts_with(b"GET /v2/project-1/servers/server-1 "));
        assert!(heads[3].starts_with(b"GET /v2/project-1/volumes/servers/server-1 "));
        if expected_requests == 11 {
            assert!(heads[6].starts_with(b"DELETE /v2/project-1/servers/server-1 "));
            assert!(heads[7].starts_with(b"GET /v2/project-1/servers/server-1 "));
            assert!(heads[10].starts_with(b"GET /v2/project-1/volumes/volume-kept "));
            assert_eq!(result.unwrap().kept_volume_ids, ["volume-kept"]);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
            assert!(
                failure
                    .error()
                    .detail::<crate::wire::product::operation::RefusedGuard>()
                    .is_some()
            );
            assert!(failure.partial().is_none());
            assert!(!format!("{failure:?}").contains("later-receipt-bearer"));
        }
    }
}

#[tokio::test]
async fn delete_settlement_rechecks_volume_inventory() {
    for (note, expected_requests) in [("ordinary", 5), ("later-receipt-bearer", 4)] {
        let inventory =
            format!(r#"[{{"uuid":"volume-boot"}},{{"uuid":"volume-kept","note":"{note}"}}]"#);
        let server = locked_server(vec![
            response(r#"{"data":{"uuid":"server-1","bootVolumeId":"volume-boot"}}"#),
            response(&inventory),
            http("202 Accepted", ""),
            http(
                "404 Not Found",
                r#"{"message":"The server server-1 was not found in the requested project inventory"}"#,
            ),
            response(r#"{"data":{"uuid":"volume-kept","status":"AVAILABLE"}}"#),
        ]);
        let client = locked_receipt_client(&server, 8);
        let (ctx, _) = RequestContext::new();
        let result = crate::testing::flow_check_scope(
            "compute delete settlement",
            None,
            client.delete_server(
                &ctx,
                DeleteServerInput {
                    server_id: "server-1".into(),
                    ..Default::default()
                },
            ),
        )
        .await;
        let expected_requests = if expected_requests == 2 {
            4
        } else if expected_requests == 5 {
            11
        } else {
            expected_requests + 4
        };
        assert_locked_delete_requests(&server, expected_requests);
        let heads = server.heads();
        assert!(heads[6].starts_with(b"DELETE /v2/project-1/servers/server-1 "));
        assert!(heads[7].starts_with(b"GET /v2/project-1/servers/server-1 "));
        if expected_requests == 11 {
            assert!(heads[10].starts_with(b"GET /v2/project-1/volumes/volume-kept "));
            assert_eq!(result.unwrap().kept_volume_ids, ["volume-kept"]);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert_eq!(
                failure.write_dispatch(),
                crate::WriteDispatch::MayHaveBeenSent
            );
            assert!(
                failure
                    .partial()
                    .is_none_or(|output| output.kept_volume_ids.is_empty())
            );
        }
    }
}

#[tokio::test]
async fn grouped_reference_quote_rechecks_each_parent() {
    use serde_json::{Value, json};

    let flavor: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/compute/price-flavors.json"
    ))
    .unwrap();
    let mut other = flavor.clone();
    other[0]["flavorZoneId"] = json!("offer-2");
    let replies = [
        (
            "zones",
            json!({"data":[{"uuid":"zone-1","name":"zone one","isEnabled":true}]}),
        ),
        ("platforms", json!([{"key":"cpu","value":"CPU"}])),
        (
            "families",
            json!([
                {"key":"general","value":"General","condition":{"codes":["cpu"]}},
                {"key":"other","value":"Other","condition":{"codes":["cpu"]}}
            ]),
        ),
        ("first flavor", flavor),
        ("second flavor", other),
        (
            "disk groups",
            json!({"volumeTypeZones":[{"id":"pool-1","name":"pool one"}]}),
        ),
        (
            "disk types",
            json!({"volumeTypes":[{"id":"disk-1","name":"basic","iops":3000,"minSize":15,"maxSize":100}]}),
        ),
        (
            "images",
            json!({"images":[{"id":"image-1","imageType":"ubuntu","imageVersion":"1","licence":false,"packageLimit":{"cpu":1,"memory":1,"diskSize":10}}]}),
        ),
    ];
    for dirty in std::iter::once(None).chain((0..replies.len()).map(Some)) {
        let responses = replies.iter().enumerate().map(|(index, (_, value))| {
            let mut value = value.clone();
            if dirty == Some(index) {
                let row = match index {
                    0 => &mut value["data"][0],
                    5 => &mut value["volumeTypeZones"][0],
                    6 => &mut value["volumeTypes"][0],
                    7 => &mut value["images"][0],
                    _ => &mut value[0],
                };
                row["unused"] = json!("later-receipt-bearer");
            }
            response(&value.to_string())
        });
        let server = TestServer::start(responses.chain([price_fixture("quote")]).collect());
        let client = receipt_client(&server, 8);
        let (ctx, _) = RequestContext::new();
        let operation = client.list_flavor_prices(&ctx, ListFlavorPricesInput::default());
        if let Some(dirty) = dirty {
            let failure = operation.await.unwrap_err();
            assert!(
                failure
                    .error()
                    .detail::<crate::wire::product::operation::RefusedGuard>()
                    .is_some(),
                "{}",
                replies[dirty].0
            );
            assert_eq!(server.requests(), 8, "{}", replies[dirty].0);
        } else {
            let output = crate::testing::flow_check_scope(
                "compute grouped reference quote",
                None,
                operation,
            )
            .await
            .unwrap();
            assert_eq!(server.requests(), 9);
            assert!(server.heads()[8].starts_with(b"POST /portal/v1/price "));
            assert_eq!(output.items.len(), 2);
            assert!(
                output
                    .items
                    .iter()
                    .all(|row| row.price.monthly_price == Some(20.0))
            );
            let quote: Value = serde_json::from_slice(&server.bodies()[8]).unwrap();
            let info = &quote["resourceInfo"];
            assert_eq!(info["flavorId"], "flavor-1");
            assert_eq!(info["zoneId"], "zone-1");
            assert_eq!(info["imageId"], "image-1");
            assert_eq!(info["rootDiskTypeId"], "disk-1");
            assert_eq!(info["rootDiskSize"], 15);
        }
    }
}

fn locked_server(responses: Vec<Response>) -> TestServer {
    TestServer::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
        )),
    )
}

fn locked_receipt_client(server: &TestServer, rotates_at: usize) -> Client {
    use crate::testing::{Product, with_write_loopback};
    let options = ConfigOptions::default()
        .with_clock(crate::testing::retry_clock())
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_credentials_provider(std::sync::Arc::new(ReceiptBearer(
            0.into(),
            rotates_at,
            "later-receipt-bearer",
        )))
        .with_endpoint_overrides(EndpointOverrides {
            vserver: Some(format!("{}/", server.origin)),
            portal: Some(format!("{}/portal/", server.origin)),
            ..Default::default()
        });
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Portal, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

fn assert_locked_delete_requests(server: &TestServer, count: usize) {
    let expected = [
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /v2/project-1/servers/server-1 ",
        "GET /v2/project-1/volumes/servers/server-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "DELETE /v2/project-1/servers/server-1 ",
        "GET /v2/project-1/servers/server-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /v2/project-1/volumes/volume-kept ",
    ];
    let heads = server.heads();
    assert_eq!(server.requests(), count);
    assert_eq!(heads.len(), count);
    for (head, expected) in heads.iter().zip(&expected[..count]) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}
