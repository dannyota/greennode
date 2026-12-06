use super::*;

#[tokio::test]
async fn endpoint_quote_requires_provenance_and_checks_catalog_placement() {
    let vserver = Server::start(vec![response(
        "200 OK",
        include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json"),
    )]);
    let vnetwork = Server::start(
        endpoint_quote_fixtures()
            .into_iter()
            .map(|body| response("200 OK", body))
            .collect(),
    );
    let config = Config::new(with_product_loopback(
        Product::Vnetwork,
        options(),
        &vnetwork,
    ))
    .unwrap();
    let (ctx, _) = RequestContext::new();
    let input = QuoteCreateEndpointInput::new(
        "edge",
        "net-00000000-0000-0000-0000-000000000002",
        "sub-00000000-0000-0000-0000-000000000003",
    );
    let failure = Client::new(&config)
        .quote_create_endpoint(&ctx, input.clone())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidConfig);
    assert!(vnetwork.heads().is_empty() && vserver.heads().is_empty());
    let options = with_product_loopback(Product::Vserver, options(), &vserver);
    let options = with_product_loopback(Product::Vnetwork, options, &vnetwork);
    let config = Config::new(options).unwrap();
    let quote = Client::new(&config)
        .quote_create_endpoint(&ctx, input)
        .await
        .unwrap();
    assert_eq!(quote.monthly_price, 712_400.0);
    assert_eq!(quote.currency, "VND");
    assert!(vserver.heads()[0].starts_with(b"GET /v1/projects "));
    let heads = vnetwork.heads();
    assert_eq!(heads.len(), 8);
    assert!(heads[0].starts_with(b"GET /vnetwork/v1/regions "));
    assert!(heads[7].starts_with(b"POST /vnetwork/billing/v1/66b500000000000000000001/pro-00000000-0000-0000-0000-000000000001/price "));
}

#[tokio::test]
async fn cold_endpoint_quote_scope_refuses_receipt_exhaustion() {
    use super::super::endpoint_quote::OP;
    use super::super::endpoint_quote_scope::EndpointQuote;

    let vserver = Server::start(vec![response(
        "200 OK",
        include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json"),
    )]);
    let vnetwork = Server::start(vec![response("200 OK", endpoint_quote_fixtures()[0])]);
    let options = with_product_loopback(Product::Vserver, options(), &vserver);
    let config = Config::new(with_product_loopback(Product::Vnetwork, options, &vnetwork)).unwrap();
    let client = Client::new(&config);
    let (ctx, _) = RequestContext::new();
    RequestContext::with_response_screening(async {
        let mut evidence = client.request_evidence(&ctx).unwrap();
        let _held: Vec<_> = (0..512)
            .map(|_| {
                evidence
                    .retain_test_receipt("test.occupied", b"{}")
                    .unwrap()
            })
            .collect();
        assert!(evidence.retain_test_receipt("test.full", b"{}").is_none());
        let result = EndpointQuote::new(&client, &ctx, &mut evidence, OP).await;
        assert_eq!(
            (result.is_ok(), vserver.requests(), vnetwork.requests()),
            (false, 1, 0)
        );
    })
    .await;
}

fn endpoint_quote_fixtures() -> [&'static str; 8] {
    [
        include_str!("../../../tests/fixtures/network/endpoint_quote_regions.json"),
        include_str!("../../../tests/fixtures/network/endpoint_quote_zones.json"),
        include_str!("../../../tests/fixtures/network/endpoint_quote_categories.json"),
        include_str!("../../../tests/fixtures/network/endpoint_quote_services.json"),
        include_str!("../../../tests/fixtures/network/endpoint_quote_packages.json"),
        include_str!("../../../tests/fixtures/network/endpoint_quote_vpcs.json"),
        include_str!("../../../tests/fixtures/network/endpoint_quote_subnets.json"),
        include_str!("../../../tests/fixtures/network/quote_create_nat.json"),
    ]
}

#[tokio::test]
async fn endpoint_quote_body_interruption_retains_context_at_discovery_and_price() {
    use crate::testing::ResponseBodyClock;
    use std::{sync::Arc, time::Duration};

    for (price, status, bearer) in [
        (false, 200, "toy-secret"),
        (true, 200, "toy-secret"),
        (false, 403, "toy-secret"),
        (true, 403, "toy-secret"),
        (false, 403, "403"),
        (false, 503, "503"),
        (false, 403, "canceled"),
        (false, 200, "canceled"),
    ] {
        let clock = Arc::new(ResponseBodyClock::new());
        let (head, _) = tokio::sync::oneshot::channel();
        let stalled = if status != 200 {
            let (eof, _) = tokio::sync::oneshot::channel();
            Response::ObserveStall {
                head: format!("HTTP/1.1 {status} Refused\r\nContent-Length: 10\r\n\r\n")
                    .into_bytes(),
                sent: head,
                eof,
            }
        } else {
            Response::Stall(head, 10)
        };
        let (projects, stages) = if price {
            let project =
                include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json");
            (
                vec![response("200 OK", project)],
                endpoint_quote_fixtures()
                    .into_iter()
                    .take(7)
                    .map(|body| response("200 OK", body))
                    .chain([stalled])
                    .collect(),
            )
        } else {
            (vec![stalled], vec![])
        };
        let vserver = Server::start(projects);
        let vnetwork = Server::start(stages);
        let options = with_product_loopback(
            Product::Vserver,
            options()
                .with_static_token(Secret::new(bearer))
                .with_clock(clock.clone()),
            &vserver,
        );
        let config =
            Config::new(with_product_loopback(Product::Vnetwork, options, &vnetwork)).unwrap();
        let client = Client::new(&config);
        let (ctx, cancel) = RequestContext::new();
        let input = QuoteCreateEndpointInput::new(
            "edge",
            "net-00000000-0000-0000-0000-000000000002",
            "sub-00000000-0000-0000-0000-000000000003",
        );
        let interrupt = async {
            clock.wait_for_body(if price { 9 } else { 1 }).await;
            cancel.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(60), async {
            tokio::join!(client.quote_create_endpoint(&ctx, input), interrupt)
        })
        .await
        .unwrap();
        let failure = result.unwrap_err();
        assert!(
            failure.error().has_identity(ErrorClass::Cancelled),
            "price stage: {price}"
        );
        if bearer == "canceled" {
            let error = failure.error();
            assert_eq!(vserver.requests(), 1);
            assert_eq!(vnetwork.requests(), 0);
            if status == 403 {
                assert!(error.has_identity(ErrorClass::PermissionDenied));
                let api = error.api_error().unwrap();
                assert_eq!((api.status(), api.code()), (Some(403), "Forbidden"));
                assert!(!format!("{api}").contains(bearer));
            } else {
                assert!(error.api_error().is_none());
            }
            assert!(!format!("{error} {failure:?}").contains(bearer));
            assert!(
                error
                    .joined_diagnostic()
                    .is_none_or(|message| !message.contains(bearer))
            );
            continue;
        }
        if status != 200 {
            let error = failure.error();
            if status == 403 {
                assert!(error.has_identity(ErrorClass::PermissionDenied));
            }
            let api = error.api_error().expect("observed refusal lost");
            let visible = (bearer == "toy-secret").then_some(status);
            let suffix = visible.map_or_else(String::new, |status| format!(" (status {status})"));
            assert_eq!(
                (api.status(), api.code()),
                (
                    visible,
                    if status == 403 {
                        "Forbidden"
                    } else {
                        "ServerError"
                    }
                )
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "network.QuoteCreateEndpoint: endpoint response withheld{suffix}\nnetwork.QuoteCreateEndpoint: context canceled"
                )
            );
        } else {
            assert!(
                failure.error().api_error().is_none(),
                "price stage: {price}"
            );
            assert_eq!(
                failure.error().to_string(),
                "network.QuoteCreateEndpoint: context canceled"
            );
        }
    }
}

#[tokio::test]
async fn endpoint_price_retains_permission_denied_when_status_is_withheld() {
    let vserver = Server::start(vec![response(
        "200 OK",
        include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json"),
    )]);
    let vnetwork = Server::start(
        endpoint_quote_fixtures()
            .into_iter()
            .take(7)
            .map(|body| response("200 OK", body))
            .chain([response("403 Forbidden", "{}")])
            .collect(),
    );
    let options = with_product_loopback(
        Product::Vserver,
        options().with_static_token(Secret::new("403")),
        &vserver,
    );
    let options = with_product_loopback(Product::Vnetwork, options, &vnetwork);
    let client = Client::new(&Config::new(options).unwrap());
    let input = QuoteCreateEndpointInput::new(
        "edge",
        "net-00000000-0000-0000-0000-000000000002",
        "sub-00000000-0000-0000-0000-000000000003",
    );
    let failure = client
        .quote_create_endpoint(&RequestContext::new().0, input)
        .await
        .unwrap_err();
    assert_eq!(vnetwork.requests(), 8);
    assert!(failure.error().has_class(ErrorClass::PermissionDenied));
    let api = failure.error().api_error().unwrap();
    assert!(api.status().is_none());
    assert!(api.observed_response_status() == Some(http::StatusCode::FORBIDDEN.as_u16()));
}

#[tokio::test]
async fn endpoint_quote_rechecks_each_authorizing_source() {
    use super::paid_receipts::{LATER, rotated_options};

    for (producer, consumer) in [
        (0, 2),
        (1, 2),
        (2, 4),
        (3, 4),
        (4, 5),
        (4, 6),
        (5, 8),
        (6, 7),
        (7, 8),
    ] {
        for extra in ["ordinary fixture value", LATER] {
            let mut bodies: Vec<serde_json::Value> = std::iter::once(include_str!(
                "../../../tests/fixtures/network/endpoint_quote_projects.json"
            ))
            .chain(endpoint_quote_fixtures())
            .map(|body| serde_json::from_str(body).unwrap())
            .collect();
            let rows = if producer == 0 { "projects" } else { "data" };
            bodies[producer][rows][0]["ignored"] = serde_json::json!(extra);
            let vserver = Server::start(vec![response("200 OK", &bodies[0].to_string())]);
            let vnetwork = Server::start(
                bodies[1..]
                    .iter()
                    .map(|body| response("200 OK", &body.to_string()))
                    .collect(),
            );
            let options = crate::testing::with_write_loopback(
                Product::Vserver,
                rotated_options(consumer),
                &vserver,
            );
            let options =
                crate::testing::with_write_loopback(Product::Vnetwork, options, &vnetwork);
            let client = Client::new(&Config::new(options).unwrap());
            let (ctx, _) = RequestContext::new();
            let input = QuoteCreateEndpointInput::new(
                "edge",
                "net-00000000-0000-0000-0000-000000000002",
                "sub-00000000-0000-0000-0000-000000000003",
            );
            let result = crate::testing::flow_check_scope(
                "endpoint_quote_rechecks_each_authorizing_source",
                None,
                RequestContext::with_response_screening(async {
                    let mut evidence = client.request_evidence(&ctx).unwrap();
                    let mut scope = super::super::endpoint_quote_scope::EndpointQuote::new(
                        &client,
                        &ctx,
                        &mut evidence,
                        "network.CreateEndpoint",
                    )
                    .await?;
                    let offer = scope.offer(&input).await?;
                    scope.check_placement(&input, &offer).await?;
                    scope.endpoint_price(&input, &offer).await
                }),
            )
            .await;
            let allowed = extra != LATER;
            assert_eq!(
                (result.is_ok(), vserver.requests(), vnetwork.requests()),
                (allowed, 1, if allowed { 8 } else { consumer - 1 }),
                "producer: {producer}, consumer: {consumer}"
            );
        }
    }
}

#[tokio::test]
async fn endpoint_price_refuses_indirect_invalid_and_unexpected_success_responses() {
    for reply in [
        Response::Http {
            status: "307 Temporary Redirect".into(),
            headers: vec![
                ("Location".into(), "/elsewhere".into()),
                ("Content-Length".into(), "2".into()),
            ],
            body: b"{}".to_vec(),
        },
        response("201 Created", endpoint_quote_fixtures()[7]),
        response("200 OK", "{invalid"),
    ] {
        let project = Server::start(vec![response(
            "200 OK",
            include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json"),
        )]);
        let network = Server::start(
            endpoint_quote_fixtures()[..7]
                .iter()
                .map(|body| response("200 OK", body))
                .chain([reply])
                .collect(),
        );
        let options = with_product_loopback(Product::Vserver, options(), &project);
        let options = with_product_loopback(Product::Vnetwork, options, &network);
        let client = Client::new(&Config::new(options).unwrap());
        let (ctx, _) = RequestContext::new();
        let input = QuoteCreateEndpointInput::new(
            "edge",
            "net-00000000-0000-0000-0000-000000000002",
            "sub-00000000-0000-0000-0000-000000000003",
        );
        let failure = client.quote_create_endpoint(&ctx, input).await.unwrap_err();
        assert_eq!(
            failure.error().api_error().unwrap().operation(),
            "network.QuoteCreateEndpoint"
        );
        assert_eq!(network.requests(), 8);
    }
}

#[tokio::test]
async fn verified_endpoint_region_cache_rechecks_the_quote_source() {
    use super::paid_receipts::{LATER, rotated_options};
    use crate::testing::with_write_loopback;

    for extra in ["ordinary fixture value", LATER] {
        let fixtures = endpoint_quote_fixtures();
        let mut region: serde_json::Value = serde_json::from_str(fixtures[0]).unwrap();
        region["data"][0]["ignored"] = serde_json::json!(extra);
        let project = include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json");
        let vserver = Server::start(vec![
            response("200 OK", project),
            response("200 OK", project),
        ]);
        let quote = || {
            fixtures[1..]
                .iter()
                .map(|body| response("200 OK", body))
                .collect::<Vec<_>>()
        };
        let vnetwork = Server::start(
            std::iter::once(response("200 OK", &region.to_string()))
                .chain(quote())
                .chain(quote())
                .collect(),
        );
        let options = with_write_loopback(Product::Vserver, rotated_options(10), &vserver);
        let options = with_write_loopback(Product::Vnetwork, options, &vnetwork);
        let client = Client::new(&Config::new(options).unwrap());
        let (ctx, _) = RequestContext::new();
        let input = QuoteCreateEndpointInput::new(
            "edge",
            "net-00000000-0000-0000-0000-000000000002",
            "sub-00000000-0000-0000-0000-000000000003",
        );
        client
            .quote_create_endpoint(&ctx, input.clone())
            .await
            .unwrap();
        let result = crate::testing::flow_check_scope(
            "verified_endpoint_region_cache_rechecks_the_quote_source",
            None,
            client.quote_create_endpoint(&ctx, input),
        )
        .await;
        let allowed = extra != LATER;
        assert_eq!(
            (result.is_ok(), vserver.requests(), vnetwork.requests()),
            (allowed, 2, if allowed { 15 } else { 8 })
        );
        assert_eq!(
            vnetwork
                .heads()
                .iter()
                .filter(|head| head.starts_with(b"GET /vnetwork/v1/regions "))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn endpoint_catalogue_uses_earlier_page_for_continuation_and_offer() {
    use super::paid_receipts::{LATER, rotated_options};
    use crate::testing::with_write_loopback;

    for stop in [None, Some(4), Some(5)] {
        let fixtures = endpoint_quote_fixtures();
        let mut replies: Vec<_> = fixtures[..2]
            .iter()
            .map(|body| response("200 OK", body))
            .collect();
        let note = if stop.is_some() {
            LATER
        } else {
            "ordinary fixture value"
        };
        let first = serde_json::json!({"success":true,"page":1,"size":1,"total":2,"totalPage":2,"data":[{"uuid":"66b500000000000000000008","isDefault":false,"ignored":note}]});
        let second = serde_json::json!({"success":true,"page":2,"size":1,"total":2,"totalPage":2,"data":[{"uuid":"66b500000000000000000009","isDefault":true}]});
        replies.extend([
            response("200 OK", &first.to_string()),
            response("200 OK", &second.to_string()),
        ]);
        replies.extend(fixtures[3..].iter().map(|body| response("200 OK", body)));
        let vserver = Server::start(vec![response(
            "200 OK",
            include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json"),
        )]);
        let vnetwork = Server::start(replies);
        let options = with_write_loopback(
            Product::Vserver,
            rotated_options(stop.unwrap_or(5)),
            &vserver,
        );
        let options = with_write_loopback(Product::Vnetwork, options, &vnetwork);
        let client = Client::new(&Config::new(options).unwrap());
        let (ctx, _) = RequestContext::new();
        let mut input = QuoteCreateEndpointInput::new(
            "edge",
            "net-00000000-0000-0000-0000-000000000002",
            "sub-00000000-0000-0000-0000-000000000003",
        );
        input.category_id = "66b500000000000000000009".into();
        let result = client.quote_create_endpoint(&ctx, input).await;
        assert_eq!(
            (result.is_ok(), vserver.requests(), vnetwork.requests()),
            (stop.is_none(), 1, stop.map_or(9, |count| count - 1))
        );
    }
}

#[tokio::test]
async fn endpoint_price_keeps_permission_denied_for_an_opaque_body() {
    for refusal in ["{}", "<html><body>Forbidden</body></html>"] {
        let project = Server::start(vec![response(
            "200 OK",
            include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json"),
        )]);
        let network = Server::start(
            endpoint_quote_fixtures()[..7]
                .iter()
                .map(|body| response("200 OK", body))
                .chain([response("403 Forbidden", refusal)])
                .collect(),
        );
        let options = with_product_loopback(Product::Vserver, options(), &project);
        let options = with_product_loopback(Product::Vnetwork, options, &network);
        let client = Client::new(&Config::new(options).unwrap());
        let input = QuoteCreateEndpointInput::new(
            "edge",
            "net-00000000-0000-0000-0000-000000000002",
            "sub-00000000-0000-0000-0000-000000000003",
        );
        let failure = client
            .quote_create_endpoint(&RequestContext::new().0, input)
            .await
            .unwrap_err();
        let api = failure.error().api_error().unwrap();
        assert_eq!(
            (network.requests(), failure.error().class(), api.status()),
            (8, ErrorClass::PermissionDenied, Some(403))
        );
        assert!(!api.message().contains("<html>"));
    }
}

#[tokio::test]
async fn concurrent_cold_endpoint_quote_uses_its_own_region_receipt() {
    use super::super::endpoint_quote::OP;
    use super::super::endpoint_quote_scope::EndpointQuote;
    use super::paid_receipts::{LATER, rotated_options};
    use crate::testing::with_write_loopback;

    for extra in ["ordinary fixture value", LATER] {
        let fixtures = endpoint_quote_fixtures();
        let project = include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json");
        let projects = Server::start(vec![
            response("200 OK", project),
            response("200 OK", project),
        ]);
        let mut region: serde_json::Value = serde_json::from_str(fixtures[0]).unwrap();
        region["data"][0]["ignored"] = serde_json::json!(extra);
        let body = region.to_string();
        let (ready, first_arrived) = tokio::sync::oneshot::channel();
        let (release_first, proceed) = tokio::sync::oneshot::channel();
        let first = Response::Gated {
            ready,
            proceed,
            response: format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        };
        let network = Server::start(
            std::iter::once(first)
                .chain(fixtures[..5].iter().map(|body| response("200 OK", body)))
                .collect(),
        );
        let options = with_write_loopback(Product::Vserver, rotated_options(4), &projects);
        let options = with_write_loopback(Product::Vnetwork, options, &network);
        let client = Client::new(&Config::new(options).unwrap());
        let (ctx, _) = RequestContext::new();
        let first = RequestContext::with_response_screening(async {
            let mut evidence = client.request_evidence(&ctx).unwrap();
            let mut scope = EndpointQuote::new(&client, &ctx, &mut evidence, OP)
                .await
                .unwrap();
            let input = QuoteCreateEndpointInput::new(
                "edge",
                "net-00000000-0000-0000-0000-000000000002",
                "sub-00000000-0000-0000-0000-000000000003",
            );
            scope.offer(&input).await.is_ok()
        });
        let second = RequestContext::with_response_screening(async {
            first_arrived.await.unwrap();
            let mut evidence = client.request_evidence(&ctx).unwrap();
            let _scope = EndpointQuote::new(&client, &ctx, &mut evidence, OP)
                .await
                .unwrap();
            release_first.send(()).unwrap();
        });
        let (accepted, ()) = tokio::join!(first, second);
        let clean = extra != LATER;
        assert_eq!(
            (accepted, projects.requests(), network.requests()),
            (clean, 2, if clean { 6 } else { 2 })
        );
    }
}

#[tokio::test]
async fn endpoint_failed_region_fallback_is_uncached_and_rechecked() {
    use super::paid_receipts::{LATER, rotated_options};

    for extra in ["ordinary fixture value", LATER] {
        let body = serde_json::json!({"ignored": extra}).to_string();
        let detail = include_str!("../../../tests/fixtures/network/get_endpoint.json");
        let server = Server::start(vec![
            response("403 Forbidden", &body),
            response("200 OK", detail),
            response("403 Forbidden", "{}"),
            response("200 OK", detail),
        ]);
        let options = rotated_options(1).with_project_id("proj-1".into());
        let config =
            Config::new(with_product_loopback(Product::Vnetwork, options, &server)).unwrap();
        let client = Client::new(&config);
        let ctx = RequestContext::new().0;
        let result = client
            .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
            .await;
        if extra == LATER {
            assert!(result.is_err());
            assert_eq!(server.requests(), 1);
        } else {
            assert!(result.is_ok());
            assert!(
                client
                    .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
                    .await
                    .is_ok()
            );
            assert_eq!(server.requests(), 4);
            let heads = server.heads();
            assert!(heads[0].starts_with(b"GET /vnetwork/v1/regions "));
            assert!(heads[1].starts_with(b"GET /vnetwork/v1/hcm-3/proj-1/endpoints/endpoint-1 "));
            assert!(heads[2].starts_with(b"GET /vnetwork/v1/regions "));
        }
    }
}

#[tokio::test]
async fn endpoint_region_no_response_uses_fallback() {
    let detail = include_str!("../../../tests/fixtures/network/get_endpoint.json");
    let server = Server::start(vec![
        Response::Close,
        Response::Close,
        Response::Close,
        Response::Close,
        response("200 OK", detail),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_static_token(Secret::new("xyz"))
        .with_clock(crate::testing::retry_clock());
    let config = Config::new(with_product_loopback(Product::Vnetwork, options, &server)).unwrap();
    let client = Client::new(&config);
    let result = client
        .get_endpoint(
            &RequestContext::new().0,
            GetEndpointInput::new("endpoint-1"),
        )
        .await;
    assert!(
        result.is_ok(),
        "requests: {}, error: {:?}",
        server.requests(),
        result.err().map(|failure| failure.error().class())
    );
    assert_eq!(server.requests(), 5);
    assert!(server.heads()[4].starts_with(b"GET /vnetwork/v1/hcm-3/proj-1/endpoints/endpoint-1 "));
}
