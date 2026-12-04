use super::*;

#[tokio::test]
async fn synthetic_package_catalog_ignores_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let classes = include_str!("../../../../tests/fixtures/monitor/quota_classes.json");
    let units = include_str!("../../../../tests/fixtures/monitor/quota_class_packages.json");
    let settings = include_str!("../../../../tests/fixtures/monitor/quota_settings.json");
    let mut packages: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/monitor/quota_v1_packages.json"
    ))
    .unwrap();
    packages[0]["id"] = serde_json::json!("v1-1");
    packages[0]["ignored"] = serde_json::json!("independent-check");
    let server = Server::start(vec![
        response(classes),
        response(&packages.to_string()),
        response(settings),
        response(units),
        response("[]"),
        response(r#"{"id":"independent-check"}"#),
        response(r#"{"id":"v1-1"}"#),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-monitor-token"));
    let config = Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
    let client = crate::monitor::Client::new(&config);
    let ctx = RequestContext::new().0;
    let (independent, known) = flow_check_scope(
        "monitor synthetic package projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .list_synthetic_packages(&ctx, crate::monitor::ListSyntheticPackagesInput)
                .await
                .unwrap();
            let independent = client
                .get_check(
                    &ctx,
                    crate::monitor::GetCheckInput::new("independent-check"),
                )
                .await;
            let known = client
                .get_check(&ctx, crate::monitor::GetCheckInput::new("v1-1"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 6);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn synthetic_quota_detail_ignores_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let quota = include_str!("../../../../tests/fixtures/monitor/quota_synthetic.json");
    let mut detail: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/monitor/quota_quota_detail.json"
    ))
    .unwrap();
    detail["ignored"] = serde_json::json!("independent-check");
    let server = Server::start(vec![
        response(quota),
        response(&detail.to_string()),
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
        "monitor synthetic quota detail projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .get_synthetic_quota(&ctx, crate::monitor::GetSyntheticQuotaInput)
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
    assert_eq!(server.requests(), 3);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn quota_usage_and_packages_ignore_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let cases = [
        (
            "aggregate",
            include_str!("../../../../tests/fixtures/monitor/remaining_quota_usage.json"),
        ),
        (
            "synthetic",
            include_str!("../../../../tests/fixtures/monitor/remaining_synthetic_usage.json"),
        ),
        (
            "email",
            include_str!("../../../../tests/fixtures/monitor/notification_usage_email.json"),
        ),
        (
            "packages",
            include_str!("../../../../tests/fixtures/monitor/notification_quote_packages.json"),
        ),
    ];
    let mut observed = Vec::new();
    for (kind, fixture) in cases {
        let mut first: serde_json::Value = serde_json::from_str(fixture).unwrap();
        if kind == "packages" {
            first[0]["ignored"] = serde_json::json!("independent-check");
        } else {
            first["ignored"] = serde_json::json!("independent-check");
        }
        let server = Server::start(vec![
            response(&first.to_string()),
            response(r#"{"id":"independent-check"}"#),
            response(r#"{"id":"emailfree"}"#),
        ]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-monitor-token"));
        let config =
            Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
        let client = crate::monitor::Client::new(&config);
        let ctx = RequestContext::new().0;
        let result = flow_check_scope(
            "monitor quota usage projection",
            &[],
            None,
            RequestContext::with_response_screening(async {
                match kind {
                    "aggregate" => client
                        .get_quota_usage(&ctx, crate::monitor::GetQuotaUsageInput)
                        .await
                        .map(drop)
                        .unwrap(),
                    "synthetic" => client
                        .get_synthetic_quota_usage(
                            &ctx,
                            crate::monitor::GetSyntheticQuotaUsageInput,
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "email" => client
                        .get_notification_quota_usage(
                            &ctx,
                            crate::monitor::GetNotificationQuotaUsageInput::new("email"),
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "packages" => client
                        .list_notification_packages(
                            &ctx,
                            crate::monitor::ListNotificationPackagesInput::new("email"),
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    _ => unreachable!(),
                }
                let independent = client
                    .get_check(
                        &ctx,
                        crate::monitor::GetCheckInput::new("independent-check"),
                    )
                    .await;
                let refused = if kind == "packages" {
                    client
                        .get_check(&ctx, crate::monitor::GetCheckInput::new("emailfree"))
                        .await
                        .err()
                        .is_some_and(|failure| {
                            failure
                                .error()
                                .api_error()
                                .is_some_and(|api| api.code() == "ResponseSourceCheck")
                        })
                } else {
                    true
                };
                (independent, refused)
            }),
        )
        .await;
        observed.push((server.requests(), result.0.is_ok(), result.1));
    }
    assert_eq!(observed, [(2, true, true); 4]);
}

#[tokio::test]
async fn notification_quota_read_ignores_dropped_fields() {
    use crate::testing::{Product, Response, flow_check_scope, with_product_loopback};
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let mut first: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/monitor/notification_quota_email.json"
    ))
    .unwrap();
    first["ignored"] = serde_json::json!("independent-check");
    let server = Server::start(vec![
        response(&first.to_string()),
        response(r#"{"id":"independent-check"}"#),
        response(r#"{"id":"quota-email"}"#),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-monitor-token"));
    let config = Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap();
    let client = crate::monitor::Client::new(&config);
    let ctx = RequestContext::new().0;
    let (independent, known) = flow_check_scope(
        "monitor quota projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .get_notification_quota(
                    &ctx,
                    crate::monitor::GetNotificationQuotaInput::new("email"),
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
                .get_check(&ctx, crate::monitor::GetCheckInput::new("quota-email"))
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
