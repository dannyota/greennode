use super::*;

#[tokio::test]
async fn dashboard_list_ignores_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let mut first: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/monitor/list_dashboards_system.json"
    ))
    .unwrap();
    first["ignored"] = serde_json::json!("independent-check");
    let server = Server::start(vec![
        response(&first.to_string()),
        response(r#"{"id":"independent-check"}"#),
        response(r#"{"id":"dash-1"}"#),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-monitor-token"));
    let config = Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
    let client = crate::monitor::Client::new(&config);
    let ctx = RequestContext::new().0;
    let (independent, known) = flow_check_scope(
        "monitor dashboard list projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .list_dashboards(
                    &ctx,
                    crate::monitor::ListDashboardsInput {
                        system: true,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let independent = client
                .get_check(
                    &ctx,
                    crate::monitor::GetCheckInput::new("independent-check"),
                )
                .await;
            let known = client
                .get_check(&ctx, crate::monitor::GetCheckInput::new("dash-1"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn log_class_read_ignores_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let mut first: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/monitor/remaining_log_classes.json"
    ))
    .unwrap();
    first[0]["ignored"] = serde_json::json!("independent-check");
    let server = Server::start(vec![
        response(&first.to_string()),
        response(r#"{"id":"independent-check"}"#),
        response(r#"{"id":"class-1"}"#),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-monitor-token"));
    let config = Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
    let client = crate::monitor::Client::new(&config);
    let ctx = RequestContext::new().0;
    let (independent, known) = flow_check_scope(
        "monitor log class projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .list_log_project_classes(&ctx, crate::monitor::ListLogProjectClassesInput)
                .await
                .unwrap();
            let independent = client
                .get_check(
                    &ctx,
                    crate::monitor::GetCheckInput::new("independent-check"),
                )
                .await;
            let known = client
                .get_check(&ctx, crate::monitor::GetCheckInput::new("class-1"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn log_project_reads_ignore_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let mut observed = Vec::new();
    for list in [false, true] {
        let fixture = if list {
            include_str!("../../../../tests/fixtures/monitor/remaining_log_projects.json")
        } else {
            include_str!("../../../../tests/fixtures/monitor/remaining_log_project.json")
        };
        let mut first: serde_json::Value = serde_json::from_str(fixture).unwrap();
        if list {
            first["content"][0]["name"] = serde_json::json!("derived-project");
        } else {
            first["name"] = serde_json::json!("derived-project");
        }
        first["ignored"] = serde_json::json!("independent-check");
        let server = Server::start(vec![
            response(&first.to_string()),
            response(r#"{"id":"independent-check"}"#),
            response(r#"{"id":"project-1"}"#),
        ]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-monitor-token"));
        let config =
            Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
        let client = crate::monitor::Client::new(&config);
        let ctx = RequestContext::new().0;
        let (independent, known) = flow_check_scope(
            "monitor log project projection",
            &[],
            None,
            RequestContext::with_response_screening(async {
                if list {
                    client
                        .list_log_projects(&ctx, crate::monitor::ListLogProjectsInput::default())
                        .await
                        .unwrap();
                } else {
                    client
                        .get_log_project(&ctx, crate::monitor::GetLogProjectInput::new("project-1"))
                        .await
                        .unwrap();
                }
                let independent = client
                    .get_check(
                        &ctx,
                        crate::monitor::GetCheckInput::new("independent-check"),
                    )
                    .await;
                let known = client
                    .get_check(&ctx, crate::monitor::GetCheckInput::new("derived-project"))
                    .await;
                (independent, known)
            }),
        )
        .await;
        let refused = known.err().is_some_and(|failure| {
            failure
                .error()
                .api_error()
                .is_some_and(|api| api.code() == "ResponseSourceCheck")
        });
        observed.push((server.requests(), independent.is_ok(), refused));
    }
    assert_eq!(observed, [(2, true, true), (2, true, true)]);
}

#[tokio::test]
async fn check_read_ignores_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let server = Server::start(vec![
        response(r#"{"id":"check-1","name":"derived-check","ignored":"independent-check"}"#),
        response(r#"{"id":"independent-check"}"#),
        response(r#"{"id":"check-1"}"#),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-monitor-token"));
    let config = Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
    let client = crate::monitor::Client::new(&config);
    let ctx = RequestContext::new().0;
    let (independent, known) = flow_check_scope(
        "monitor check projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .get_check(&ctx, crate::monitor::GetCheckInput::new("check-1"))
                .await
                .unwrap();
            let independent = client
                .get_check(
                    &ctx,
                    crate::monitor::GetCheckInput::new("independent-check"),
                )
                .await;
            let known = client
                .get_check(&ctx, crate::monitor::GetCheckInput::new("derived-check"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn check_and_location_lists_ignore_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let mut observed = Vec::new();
    for locations in [false, true] {
        let server = Server::start(vec![
            response(r#"[{"id":"check-1","ignored":"independent-check"}]"#),
            response(r#"{"id":"independent-check"}"#),
            response(r#"{"id":"check-1"}"#),
        ]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-monitor-token"));
        let config =
            Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
        let client = crate::monitor::Client::new(&config);
        let ctx = RequestContext::new().0;
        let (independent, known) = flow_check_scope(
            "monitor list projection",
            &[],
            None,
            RequestContext::with_response_screening(async {
                if locations {
                    client
                        .list_locations(&ctx, crate::monitor::ListLocationsInput)
                        .await
                        .unwrap();
                } else {
                    client
                        .list_checks(&ctx, crate::monitor::ListChecksInput)
                        .await
                        .unwrap();
                }
                let independent = client
                    .get_check(
                        &ctx,
                        crate::monitor::GetCheckInput::new("independent-check"),
                    )
                    .await;
                let known = client
                    .get_check(&ctx, crate::monitor::GetCheckInput::new("check-1"))
                    .await;
                (independent, known)
            }),
        )
        .await;
        let refused = known.err().is_some_and(|failure| {
            failure
                .error()
                .api_error()
                .is_some_and(|api| api.code() == "ResponseSourceCheck")
        });
        observed.push((server.requests(), independent.is_ok(), refused));
    }
    assert_eq!(observed, [(2, true, true), (2, true, true)]);
}

#[tokio::test]
async fn channel_lists_ignore_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let mut observed = Vec::new();
    for types in [true, false] {
        let fixture = if types {
            include_str!("../../../../tests/fixtures/monitor/remaining_channel_types.json")
        } else {
            include_str!("../../../../tests/fixtures/monitor/remaining_channels.json")
        };
        let mut first: serde_json::Value = serde_json::from_str(fixture).unwrap();
        first["ignored"] = serde_json::json!("independent-check");
        let known_id = if types { "type-1" } else { "channel-1" };
        let known_body = format!(r#"{{"id":"{known_id}"}}"#);
        let server = Server::start(vec![
            response(&first.to_string()),
            response(r#"{"id":"independent-check"}"#),
            response(&known_body),
        ]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-monitor-token"));
        let config =
            Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
        let client = crate::monitor::Client::new(&config);
        let ctx = RequestContext::new().0;
        let (independent, known) = flow_check_scope(
            "monitor channel projection",
            &[],
            None,
            RequestContext::with_response_screening(async {
                if types {
                    client
                        .list_channel_types(&ctx, crate::monitor::ListChannelTypesInput)
                        .await
                        .unwrap();
                } else {
                    client
                        .list_channels(&ctx, crate::monitor::ListChannelsInput::default())
                        .await
                        .unwrap();
                }
                let independent = client
                    .get_check(
                        &ctx,
                        crate::monitor::GetCheckInput::new("independent-check"),
                    )
                    .await;
                let known = client
                    .get_check(&ctx, crate::monitor::GetCheckInput::new(known_id))
                    .await;
                (independent, known)
            }),
        )
        .await;
        let refused = known.err().is_some_and(|failure| {
            failure
                .error()
                .api_error()
                .is_some_and(|api| api.code() == "ResponseSourceCheck")
        });
        observed.push((server.requests(), independent.is_ok(), refused));
    }
    assert_eq!(observed, [(2, true, true), (2, true, true)]);
}

#[tokio::test]
async fn dashboard_read_ignores_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let fixture = include_str!("../../../../tests/fixtures/monitor/get_dashboard_system.json");
    let mut first: serde_json::Value = serde_json::from_str(fixture).unwrap();
    first["ignored"] = serde_json::json!("independent-dashboard");
    let second = fixture.replace("dash-1", "independent-dashboard");
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let server = Server::start(vec![response(&first.to_string()), response(&second)]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-monitor-token"));
    let config = Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
    let client = crate::monitor::Client::new(&config);
    let ctx = RequestContext::new().0;
    let result = flow_check_scope(
        "monitor dashboard projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .get_dashboard(&ctx, crate::monitor::GetDashboardInput::new("dash-1"))
                .await
                .unwrap();
            client
                .get_dashboard(
                    &ctx,
                    crate::monitor::GetDashboardInput::new("independent-dashboard"),
                )
                .await
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(result.is_ok());
}

#[tokio::test]
async fn projected_monitor_read_ignores_dropped_fields() {
    use super::super::{Family, Read, ReadGuards};
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    use crate::wire::product::evidence::Evidence;

    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let server = Server::start(vec![
        response(r#"{"id":"selected-value","ignored":"independent-value"}"#),
        response("{}"),
        response("{}"),
    ]);
    let config = Config::new(with_product_loopback(
        Product::Monitor,
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-monitor-token")),
        &server,
    ))
    .unwrap();
    let client = crate::monitor::Client::new(&config);
    let ctx = RequestContext::new().0;
    let producer = Read {
        id: "monitor.TestProjection",
        route: "fixture/source",
        limit: 1024,
        family: Family::Plain { strict: true },
    };
    let consumer = Read {
        id: "monitor.TestIndependent",
        route: "fixture/{}",
        ..producer
    };
    let (independent, known) = flow_check_scope(
        "monitor projected read",
        &[],
        None,
        RequestContext::with_response_screening(async {
            let mut evidence = Evidence::new();
            client
                .read_status_projected(
                    &ctx,
                    &producer,
                    (&[], &[]),
                    &mut evidence,
                    ReadGuards::default(),
                    |raw, _| {
                        let value: serde_json::Value = serde_json::from_str(raw.get()).unwrap();
                        Ok(value["id"].as_str().unwrap().to_owned())
                    },
                )
                .await
                .unwrap();
            let independent = client
                .read_status_projected(
                    &ctx,
                    &consumer,
                    (&["independent-value"], &[]),
                    &mut evidence,
                    ReadGuards::default(),
                    |_, _| Ok(()),
                )
                .await;
            let known = client
                .read_status_projected(
                    &ctx,
                    &consumer,
                    (&["selected-value"], &[]),
                    &mut evidence,
                    ReadGuards::default(),
                    |_, _| Ok(()),
                )
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.err().unwrap().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn otp_challenge_reference_is_not_a_flow_operand() {
    use crate::testing::{Product, Response, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let server = Server::start(vec![
        response(r#"{"ref":"toy-otp-reference","expiredAt":946684800000}"#),
        response(r#"{"id":"toy-otp-reference"}"#),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-monitor-token"));
    let config = Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
    let client = crate::monitor::Client::new(&config);
    let ctx = RequestContext::new().0;
    let result =
        crate::testing::flow_check_composite_scope("OTP secret exclusion", &[], None, async {
            client
                .send_channel_otp(
                    &ctx,
                    crate::monitor::SendChannelOtpInput::new("Email", "example@example.test"),
                )
                .await
                .unwrap();
            client
                .get_check(
                    &ctx,
                    crate::monitor::GetCheckInput::new("toy-otp-reference"),
                )
                .await
        })
        .await;
    assert_eq!(server.requests(), 2);
    assert!(result.is_ok());
}

#[tokio::test]
async fn check_origins_exclude_urls_and_header_values() {
    use crate::testing::{Product, with_product_loopback};
    let server = Server::start(vec![]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-monitor-token"));
    let config = Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
    let client = crate::monitor::Client::new(&config);
    let (ctx, cancel) = RequestContext::new();
    cancel.cancel();
    let url_secret = "https://toy-user:toy-password@example.test/";
    let header_secret = "toy-header-value";
    crate::testing::flow_check_composite_scope("check URL origin", &[], None, async {
        let mut create = crate::monitor::CreateCheckInput::new(
            "public-check-name",
            url_secret,
            vec!["location".into()],
        );
        create.headers.insert("X-Test".into(), header_secret.into());
        let _ = client.create_check(&ctx, create).await;
        let mut update = crate::monitor::UpdateCheckInput::new("public-check-id");
        update.url = Some(url_secret.into());
        update.headers = Some(
            [("X-Test".into(), header_secret.into())]
                .into_iter()
                .collect(),
        );
        let _ = client.update_check(&ctx, update).await;
        assert!(crate::testing::flow_origin_contains("public-check-name"));
        assert!(crate::testing::flow_origin_contains("public-check-id"));
        assert!(!crate::testing::flow_origin_contains(url_secret));
        assert!(!crate::testing::flow_origin_contains(header_secret));
    })
    .await;
    assert_eq!(server.requests(), 0);
}
