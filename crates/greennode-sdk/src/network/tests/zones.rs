use super::refusals::nat_detail_config;
use super::*;

const ZONE_BODY: &str = r#"{"success":true,"data":[{"uuid":"zone-1","gatewayUrl":"https://hcm-3-vnetwork.console.greennode.ai/vnetwork-gateway/"}]}"#;

#[tokio::test]
async fn endpoint_region_redirect_stops_before_fallback() {
    for (body, status) in [("{}", Some(307)), (r#"{"note":"xyz"}"#, None)] {
        let server = Server::start(vec![
            Response::Http {
                status: "307 Temporary Redirect".into(),
                headers: vec![
                    ("Location".into(), "/other".into()),
                    ("Content-Length".into(), body.len().to_string()),
                ],
                body: body.as_bytes().to_vec(),
            },
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/get_endpoint.json"),
            ),
        ]);
        let config = nat_detail_config(&server, true);
        let result = Client::new(&config)
            .get_endpoint(
                &RequestContext::new().0,
                GetEndpointInput::new("endpoint-1"),
            )
            .await;
        assert_eq!((server.requests(), result.is_ok()), (1, false));
        let failure = result.unwrap_err();
        assert!(crate::wire::product::operation::TerminalGuardRedirect::is_in(failure.error()));
        assert_eq!(
            failure
                .error()
                .api_error()
                .and_then(crate::ApiError::status),
            status
        );
        assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotAWrite);
        assert!(server.heads()[0].starts_with(b"GET /vnetwork/v1/regions "));
    }
}

#[tokio::test]
async fn exhausted_endpoint_region_lookup_does_not_populate_cache() {
    let server = Server::start(vec![
        response("200 OK", ZONE_BODY),
        response(
            "200 OK",
            include_str!("../../../tests/fixtures/network/get_endpoint.json"),
        ),
    ]);
    let client = Client::new(&nat_detail_config(&server, true));
    let ctx = RequestContext::new().0;
    let result = crate::wire::product::exit::credential_limit_fixture(
        0,
        client.get_endpoint(&ctx, GetEndpointInput::new("endpoint-1")),
    )
    .await;
    let failure = result.unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 0);
    assert!(client.endpoint_zone.get().is_none());
    client
        .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
        .await
        .unwrap();
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn endpoint_reads_look_up_the_zone_once_per_client_and_its_clones() {
    let server = Server::start(vec![
        response("200 OK", ZONE_BODY),
        response(
            "200 OK",
            include_str!("../../../tests/fixtures/network/get_endpoint.json"),
        ),
        response(
            "200 OK",
            include_str!("../../../tests/fixtures/network/get_endpoint.json"),
        ),
        response(
            "200 OK",
            include_str!("../../../tests/fixtures/network/list_endpoints.json"),
        ),
    ]);
    let config = nat_detail_config(&server, true);
    let client = Client::new(&config);
    let (ctx, _) = RequestContext::new();
    client
        .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
        .await
        .unwrap();
    client
        .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
        .await
        .unwrap();
    client
        .clone()
        .list_endpoints(&ctx, ListEndpointsInput::default())
        .await
        .unwrap();
    let heads = server.heads();
    assert_eq!(heads.len(), 4);
    assert!(heads[0].starts_with(b"GET /vnetwork/v1/regions "));
    assert!(
        heads[1..]
            .iter()
            .all(|head| !head.starts_with(b"GET /vnetwork/v1/regions "))
    );
}

#[tokio::test]
#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
async fn warmed_endpoint_cache_requires_source_in_fresh_scope() {
    let detail = include_str!("../../../tests/fixtures/network/get_endpoint.json");
    let server = Server::start(vec![
        response("200 OK", ZONE_BODY),
        response("200 OK", detail),
        response("200 OK", detail),
    ]);
    let config = nat_detail_config(&server, true);
    let client = Client::new(&config);
    let (ctx, _) = RequestContext::new();
    let get = || client.get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"));
    assert!(get().await.is_ok());
    assert_eq!(server.requests(), 2);
    let result = crate::testing::flow_check_scope(
        "warmed_endpoint_cache_requires_source_in_fresh_scope",
        &[],
        None,
        RequestContext::with_response_screening(async {
            use super::super::inventory::{InventoryRead, InventoryStyle, Selection};
            use crate::wire::product::guard::SourceSet;

            let cached = client.endpoint_zone.get().unwrap();
            let (zone, _) = cached.get();
            let mut evidence = client.request_evidence(&ctx).unwrap();
            let route = InventoryRead {
                id: "network.GetEndpoint",
                template: "vnetwork/v1/{}/{}/endpoints/{}",
                style: InventoryStyle::Plain,
            };
            let base = crate::endpoint::Base::parse(&server.origin).unwrap();
            client
                .inventory(
                    &ctx,
                    &base,
                    route,
                    Selection::path(&[&zone.uuid, "proj-1", "endpoint-1"], &SourceSet::default()),
                    &mut evidence,
                    |_, _| Ok(()),
                )
                .await
        }),
    )
    .await;
    assert_eq!((result.is_ok(), server.requests()), (false, 2));
    let error = result.unwrap_err();
    let api = error.api_error().unwrap();
    assert_eq!(api.operation(), "network.ListVNetworkRegions");
    assert_eq!(api.code(), "ResponseSourceCheck");

    assert!(
        crate::testing::flow_check_scope("declared_endpoint_cache", &[], None, get())
            .await
            .is_ok()
    );
    assert_eq!(server.requests(), 3);
    assert!(server.heads()[2].starts_with(b"GET /vnetwork/v1/zone-1/proj-1/endpoints/endpoint-1 "));
}

#[tokio::test]
async fn endpoint_zone_cache_ignores_dropped_region_fields() {
    cached_region_ignores_dropped_field(false).await;
}

#[tokio::test]
async fn endpoint_verified_zone_cache_ignores_dropped_region_fields() {
    cached_region_ignores_dropped_field(true).await;
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
async fn cached_region_ignores_dropped_field(verified: bool) {
    use super::super::inventory::{InventoryRead, InventoryStyle, Selection};
    use crate::wire::product::guard::SourceSet;

    let region = if verified {
        include_str!("../../../tests/fixtures/network/endpoint_quote_regions.json")
    } else {
        ZONE_BODY
    };
    let mut region: serde_json::Value = serde_json::from_str(region).unwrap();
    region["data"][0]["ignored"] = serde_json::json!("independent-value");
    let detail = include_str!("../../../tests/fixtures/network/get_endpoint.json");
    let server = Server::start(vec![
        response("200 OK", &region.to_string()),
        response("200 OK", detail),
        response("200 OK", detail),
        response("200 OK", detail),
    ]);
    let project = Server::start(vec![response(
        "200 OK",
        include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json"),
    )]);
    let options = with_product_loopback(Product::Vserver, options(), &project);
    let config = Config::new(with_product_loopback(Product::Vnetwork, options, &server)).unwrap();
    let client = Client::new(&config);
    let ctx = RequestContext::new().0;
    if verified {
        crate::wire::product::exit::scope(async {
            let mut evidence = client.request_evidence(&ctx).unwrap();
            super::super::endpoint_quote_scope::EndpointQuote::new(
                &client,
                &ctx,
                &mut evidence,
                super::super::endpoint_quote::OP,
            )
            .await
            .unwrap();
        })
        .await;
    } else {
        client
            .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
            .await
            .unwrap();
    }
    let warm_requests = server.requests();
    assert_eq!(warm_requests, if verified { 1 } else { 2 });
    let result = crate::testing::flow_check_scope(
        "cached region dropped field",
        &[],
        None,
        RequestContext::with_response_screening(async {
            let cached = if verified {
                client.endpoint_verified_zone.get().unwrap()
            } else {
                client.endpoint_zone.get().unwrap()
            };
            let _ = cached.get();
            let mut evidence = client.request_evidence(&ctx).unwrap();
            let route = InventoryRead {
                id: "network.GetEndpoint",
                template: "vnetwork/v1/{}/{}/endpoints/{}",
                style: InventoryStyle::Plain,
            };
            let base = crate::endpoint::Base::parse(&server.origin).unwrap();
            client
                .inventory(
                    &ctx,
                    &base,
                    route,
                    Selection::path(
                        &["zone-unrelated", "project-unrelated", "independent-value"],
                        &SourceSet::default(),
                    ),
                    &mut evidence,
                    |_, _| Ok(()),
                )
                .await
        }),
    )
    .await;
    assert_eq!(server.requests(), warm_requests + 1);
    assert!(result.is_ok());
    assert_eq!(project.requests(), 1);
}

#[tokio::test]
async fn nat_reads_look_up_the_zone_each_time() {
    let nat = include_str!("../../../tests/fixtures/network/get_nat_instance.json");
    let server = Server::start(vec![
        response("200 OK", ZONE_BODY),
        response("200 OK", nat),
        response("200 OK", ZONE_BODY),
        response("200 OK", nat),
    ]);
    let config = nat_detail_config(&server, true);
    let client = Client::new(&config);
    let (ctx, _) = RequestContext::new();
    for _ in 0..2 {
        client
            .get_nat_instance(&ctx, GetNatInstanceInput::new("nat-1"))
            .await
            .unwrap();
    }
    let heads = server.heads();
    assert_eq!(heads.len(), 4);
    for index in [0, 2] {
        assert!(heads[index].starts_with(b"GET /vnetwork/v1/regions "));
    }
}

struct RotatingToken(std::sync::atomic::AtomicUsize);

impl crate::CredentialsProvider for RotatingToken {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<crate::Token, crate::Error>> + Send + 'a>>
    {
        Box::pin(async move {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let token = if n < 2 { "first-token" } else { "zone-1" };
            Ok(crate::Token::new(Secret::new(token), None))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn cached_endpoint_zone_is_refused_when_a_later_token_reflects_it() {
    let server = Server::start(vec![
        response("200 OK", ZONE_BODY),
        response(
            "200 OK",
            include_str!("../../../tests/fixtures/network/get_endpoint.json"),
        ),
        response(
            "200 OK",
            include_str!("../../../tests/fixtures/network/get_endpoint.json"),
        ),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_credentials_provider(std::sync::Arc::new(RotatingToken(
            std::sync::atomic::AtomicUsize::new(0),
        )));
    let config = Config::new(with_product_loopback(Product::Vnetwork, options, &server)).unwrap();
    let client = Client::new(&config);
    let (ctx, _) = RequestContext::new();
    client
        .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
        .await
        .unwrap();
    assert_eq!(server.heads().len(), 2);
    let failure = client
        .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(server.heads().len(), 2);
}

#[tokio::test]
async fn endpoint_tag_reflections_are_invalid_responses() {
    let server = Server::start(vec![
        response(
            "200 OK",
            r#"{"projects":[{"projectId":"proj-1","region":"hcm-3","userId":61}]}"#,
        ),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"abceHl6def","resourceUuid":"endpoint-1"}]}"#,
        ),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_static_token(Secret::new("xyz"));
    let options = with_product_loopback(Product::Vserver, options, &server);
    let config = Config::new(with_product_loopback(Product::Vnetwork, options, &server)).unwrap();
    let (ctx, _) = RequestContext::new();
    let failure = Client::new(&config)
        .list_endpoint_tags(&ctx, ListEndpointTagsInput::new("endpoint-1"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn explicit_list_zone_keeps_the_senders_error() {
    let server = Server::start(vec![response("200 OK", r#"{"data":[]}"#)]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_credentials_provider(std::sync::Arc::new(RotatingToken(
            std::sync::atomic::AtomicUsize::new(2),
        )));
    let config = Config::new(with_product_loopback(Product::Vnetwork, options, &server)).unwrap();
    let (ctx, _) = RequestContext::new();
    let input = ListEndpointsInput {
        zone_id: "zone-1".into(),
        ..Default::default()
    };
    let failure = Client::new(&config)
        .list_endpoints(&ctx, input)
        .await
        .unwrap_err();
    assert_senders_refusal(failure.error());
    assert!(server.heads().is_empty());
}

struct FixedToken(&'static str);

impl crate::CredentialsProvider for FixedToken {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<crate::Token, crate::Error>> + Send + 'a>>
    {
        Box::pin(async move { Ok(crate::Token::new(Secret::new(self.0), None)) })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn region_name_fallback_zone_keeps_the_senders_error() {
    let server = Server::start(vec![response("200 OK", r#"{"success":true,"data":[]}"#)]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_credentials_provider(std::sync::Arc::new(FixedToken("hcm-3")));
    let config = Config::new(with_product_loopback(Product::Vnetwork, options, &server)).unwrap();
    let (ctx, _) = RequestContext::new();
    let failure = Client::new(&config)
        .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
        .await
        .unwrap_err();
    assert_senders_refusal(failure.error());
    assert_eq!(server.heads().len(), 1);
}

fn assert_senders_refusal(error: &Error) {
    assert_eq!(error.class(), ErrorClass::InvalidInput);
    assert!(error.api_error().is_none());
}

#[tokio::test]
async fn cold_endpoint_region_source_refuses_dependent_read() {
    endpoint_region_source_refuses_dependent_read(false).await;
}

#[tokio::test]
async fn cached_endpoint_region_source_refuses_dependent_read() {
    endpoint_region_source_refuses_dependent_read(true).await;
}

async fn endpoint_region_source_refuses_dependent_read(cached: bool) {
    use super::paid_receipts::{LATER, rotated_options};

    let detail = include_str!("../../../tests/fixtures/network/get_endpoint.json");
    for fallback in [false, true] {
        if cached && fallback {
            continue;
        }
        for extra in ["ordinary fixture value", LATER] {
            let mut body: serde_json::Value = serde_json::from_str(ZONE_BODY).unwrap();
            if fallback {
                body["data"] = serde_json::json!([]);
            }
            body["ignored"] = serde_json::json!(extra);
            let server = Server::start(vec![
                response("200 OK", &body.to_string()),
                response("200 OK", detail),
                response("200 OK", detail),
            ]);
            let options =
                rotated_options(if cached { 2 } else { 1 }).with_project_id("proj-1".into());
            let config =
                Config::new(with_product_loopback(Product::Vnetwork, options, &server)).unwrap();
            let client = Client::new(&config);
            let (ctx, _) = RequestContext::new();
            let get = || client.get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"));
            if cached {
                get().await.unwrap();
            }
            let result = get().await;
            let allowed = extra != LATER;
            assert_eq!(
                (result.is_ok(), server.requests()),
                (allowed, 1 + usize::from(cached) + usize::from(allowed)),
                "cached: {cached}, fallback: {fallback}"
            );
            if allowed {
                let zone = if fallback { "hcm-3" } else { "zone-1" };
                let head = format!("GET /vnetwork/v1/{zone}/proj-1/endpoints/endpoint-1 ");
                assert!(server.heads().last().unwrap().starts_with(head.as_bytes()));
            }
        }
    }
}

#[tokio::test]
async fn nat_region_source_stops_on_the_first_malformed_redirect() {
    let server = Server::start(
        (0..4)
            .map(|_| Response::Http {
                status: "307 Temporary Redirect".into(),
                headers: vec![
                    ("Location".into(), "/other#fragment".into()),
                    ("Content-Length".into(), "2".into()),
                ],
                body: b"{}".to_vec(),
            })
            .collect(),
    );
    let options = options()
        .with_clock(crate::testing::retry_clock())
        .with_project_id("proj-1".into());
    let config = Config::new(with_product_loopback(Product::Vnetwork, options, &server)).unwrap();
    let failure = Client::new(&config)
        .get_nat_instance(&RequestContext::new().0, GetNatInstanceInput::new("nat-1"))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /vnetwork/v1/regions "));
    assert!(crate::wire::product::operation::TerminalGuardRedirect::is_in(failure.error()));
}

#[tokio::test]
async fn v_network_regions_then_list_endpoints_ignores_dropped_fields_in_flow_check() {
    use crate::testing::flow_check_scope;

    let server = Server::start(vec![
        response(
            "200 OK",
            r#"{"data":[{"uuid":"zone-discovered","name":"hcm-3"}],"projectId":"proj-1"}"#,
        ),
        response(
            "200 OK",
            r#"{"data":[],"page":1,"size":10000,"totalPage":0,"total":0}"#,
        ),
    ]);
    let config = Config::new(with_product_loopback(
        Product::Vnetwork,
        options().with_project_id("proj-1".into()),
        &server,
    ))
    .unwrap();
    let client = Client::new(&config);
    let (ctx, _) = RequestContext::new();
    let (regions, endpoints) = flow_check_scope(
        "v_network_regions_dropped_project_id",
        &[],
        None,
        RequestContext::with_response_screening(async {
            let regions = client
                .list_v_network_regions(&ctx, ListVNetworkRegionsInput::default())
                .await
                .unwrap();
            let endpoints = client
                .list_endpoints(
                    &ctx,
                    ListEndpointsInput {
                        zone_id: "zone-explicit".into(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            (regions, endpoints)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert_eq!(regions.items.len(), 1);
    assert!(endpoints.items.is_empty());
}

#[tokio::test]
async fn read_query_ignores_dropped_fields_in_flow_check() {
    use crate::testing::flow_check_scope;

    let nat_one = include_str!("../../../tests/fixtures/network/get_nat_instance.json").replacen(
        r#""ignored":"example""#,
        r#""projectId":"proj-1""#,
        1,
    );
    let nat_three = include_str!("../../../tests/fixtures/network/get_nat_instance.json")
        .replace(r#""nat-1""#, r#""nat-3""#);
    let vnetwork = Server::start(vec![
        response("200 OK", &nat_one),
        response(
            "200 OK",
            r#"{"success":true,"data":[{"uuid":"rule-1","protocol":"TCP","etherType":"IPv4","direction":"ingress","portRangeMin":80,"portRangeMax":80,"isSystem":false}],"projectId":"proj-1"}"#,
        ),
        response(
            "200 OK",
            r#"{"success":true,"data":[],"page":1,"size":10,"totalPage":0,"total":0,"projectId":"proj-1"}"#,
        ),
        response("200 OK", &nat_three),
    ]);
    let vserver = Server::start(vec![
        response(
            "200 OK",
            r#"{"data":[{"uuid":"bw-1","name":"pkg","type":"DEDICATED","description":"desc","bandwidth":100}],"projectId":"proj-1"}"#,
        ),
        response("200 OK", r#"{"data":[]}"#),
    ]);
    let opts = with_product_loopback(
        Product::Vnetwork,
        options().with_project_id("proj-1".into()),
        &vnetwork,
    );
    let config = Config::new(with_product_loopback(Product::Vserver, opts, &vserver)).unwrap();
    let client = Client::new(&config);
    let (ctx, _) = RequestContext::new();
    let (first_nat, rules, nats, second_nat, first_bw, second_bw) = flow_check_scope(
        "read_query_dropped_project_id",
        &[],
        None,
        RequestContext::with_response_screening(async {
            let mut detail_in = GetNatInstanceInput::new("nat-1");
            detail_in.zone_id = "zone-1".into();
            let first_nat = client.get_nat_instance(&ctx, detail_in).await.unwrap();
            let mut rules_in = ListNatInboundRulesInput::new("nat-2");
            rules_in.zone_id = "zone-1".into();
            let rules = client.list_nat_inbound_rules(&ctx, rules_in).await.unwrap();
            let nats = client
                .list_nat_instances(
                    &ctx,
                    ListNatInstancesInput {
                        zone_id: "zone-1".into(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let mut detail_two = GetNatInstanceInput::new("nat-3");
            detail_two.zone_id = "zone-1".into();
            let second_nat = client.get_nat_instance(&ctx, detail_two).await.unwrap();
            let first_bw = client
                .list_bandwidth_packages(&ctx, ListBandwidthPackagesInput::default())
                .await
                .unwrap();
            let second_bw = client
                .list_bandwidth_packages(&ctx, ListBandwidthPackagesInput::default())
                .await
                .unwrap();
            (first_nat, rules, nats, second_nat, first_bw, second_bw)
        }),
    )
    .await;
    assert_eq!(vnetwork.requests(), 4);
    assert_eq!(vserver.requests(), 2);
    assert_eq!(first_nat.nat.id, "nat-1");
    assert_eq!(rules.items.len(), 1);
    assert!(nats.items.is_empty());
    assert_eq!(second_nat.nat.id, "nat-3");
    assert_eq!(first_bw.items.len(), 1);
    assert!(second_bw.items.is_empty());
}
