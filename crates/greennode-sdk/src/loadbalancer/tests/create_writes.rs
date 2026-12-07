mod regressions;
use super::*;
use crate::WriteDispatch;

const CERT: &str = "-----BEGIN CERTIFICATE-----\nY2E=\n-----END CERTIFICATE-----\n";
const KEY: &str = "-----BEGIN PRIVATE KEY-----\ndG95LWtleQ==\n-----END PRIVATE KEY-----\n";
const PASSPHRASE: &str = "toy-passphrase";

fn tls_input() -> ImportCertificateInput {
    let mut input = ImportCertificateInput::new("toy-tls", CERTIFICATE_TYPE_TLS, CERT);
    input.private_key = Secret::new(KEY);
    input.passphrase = Secret::new(PASSPHRASE);
    input
}

#[tokio::test]
async fn import_uses_regional_post_once_and_withholds_key_and_retry_diagnostics() {
    let server = Server::start(vec![
        response(
            "201 Created",
            r#"{"data":{"uuid":"cert_1","name":"toy%2Dpassphrase"}}"#,
        ),
        response(
            "503 Service Unavailable",
            r#"{"code":"dG95LWtleQ==","message":"partial secret echo"}"#,
        ),
    ]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let mut misuse = tls_input();
    misuse.certificate_chain = KEY.into();
    assert_eq!(
        client
            .import_certificate(&ctx, misuse)
            .await
            .unwrap_err()
            .write_dispatch(),
        WriteDispatch::NotSent
    );
    let input = tls_input();
    let debug = format!("{input:?}");
    assert!(!debug.contains(PASSPHRASE) && !debug.contains("PRIVATE KEY"));
    let imported = client
        .import_certificate(&ctx, input.clone())
        .await
        .unwrap();
    assert_eq!(imported.certificate.uuid, "cert_1");
    assert_eq!(imported.certificate.name, "<redacted>");
    let failure = client.import_certificate(&ctx, input).await.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(
        failure.error().api_error().unwrap().message(),
        IMPORT_CERTIFICATE_WITHHELD_MESSAGE
    );
    let debug = format!("{failure:?}");
    assert!(!debug.contains("partial secret echo") && !debug.contains("dG95LWtleQ=="));
    assert_eq!(server.requests(), 2);
    assert!(
        server
            .heads()
            .iter()
            .all(|head| head.starts_with(b"POST /regional/v2/proj-1/cas "))
    );
    let bodies = server.bodies();
    let submitted: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
    assert!(submitted["privateKey"].as_str() == Some(KEY));
    assert!(submitted["passphrase"].as_str() == Some(PASSPHRASE));
    assert!(submitted.get("certificateChain").is_none());
}

fn create() -> CreateLoadBalancerInput {
    CreateLoadBalancerInput {
        name: "toy-lb".into(),
        package_id: "package-1".into(),
        r#type: "Layer 4".into(),
        scheme: "Internal".into(),
        subnet_id: "subnet-1".into(),
        zone_id: "zone-1".into(),
        max_price: 9.0,
        no_wait: true,
    }
}

#[tokio::test]
async fn create_refuses_unpriced_and_over_cap_quotes_and_sends_each_accepted_order_once() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":0}"#),
        response("200 OK", r#"{"optimumPrice":10}"#),
        response("200 OK", r#"{"optimumPrice":9}"#),
        response(
            "503 Service Unavailable",
            r#"{"message":"order status unknown"}"#,
        ),
    ]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    for class in [ErrorClass::Unpriced, ErrorClass::PriceAboveMax] {
        let failure = client
            .create_load_balancer(&ctx, create())
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), class);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }
    let failure = client
        .create_load_balancer(&ctx, create())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    let heads = server.heads();
    assert_eq!(heads.len(), 4);
    assert!(
        heads[..3]
            .iter()
            .all(|head| head.starts_with(b"POST /billing/v1/price "))
    );
    assert!(heads[3].starts_with(b"POST /regional/v2/proj-1/loadBalancers "));
    let bodies = server.bodies();
    let order: serde_json::Value = serde_json::from_slice(&bodies[3]).unwrap();
    assert_eq!(
        order,
        serde_json::json!({"name":"toy-lb","packageId":"package-1","scheme":"Internal","subnetId":"subnet-1","type":"Layer 4","zoneId":"zone-1","autoScalable":false,"isPoc":false})
    );
}

#[tokio::test]
async fn create_uses_no_ambiguous_id_for_confirmation_and_rejects_truncated_404() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("202 Accepted", r#"{"uuid":"lb-1","UUID":"lb-2"}"#),
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("202 Accepted", r#"{"uuid":"lb-1"}"#),
        Response::RawClose(b"HTTP/1.1 404 Not Found\r\nContent-Length: 40\r\n\r\n{}".to_vec()),
    ]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let input = CreateLoadBalancerInput {
        no_wait: false,
        ..create()
    };
    let failure = client
        .create_load_balancer(&ctx, input.clone())
        .await
        .unwrap_err();
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 2);
    let failure = client.create_load_balancer(&ctx, input).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().receipt_refused());
    assert_eq!(failure.error().api_error().unwrap().code(), "");
    assert_eq!(failure.partial().unwrap().load_balancer.uuid, "lb-1");
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn resize_skips_the_current_package_and_requires_a_complete_acceptance() {
    let current = r#"{"data":{"uuid":"lb-1","packageId":"package-1","progressStatus":"CREATED"}}"#;
    let server = Server::start(vec![
        response("200 OK", current),
        response("200 OK", current),
        response("200 OK", current),
        response("200 OK", r#"{"optimumPrice":-3}"#),
        Response::RawClose(b"HTTP/1.1 202 Accepted\r\nContent-Length: 40\r\n\r\n{}".to_vec()),
    ]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let mut input = ResizeLoadBalancerInput {
        load_balancer_id: "lb-1".into(),
        package_id: "package-1".into(),
        no_wait: true,
        ..Default::default()
    };
    assert!(
        !client
            .resize_load_balancer(&ctx, input.clone())
            .await
            .unwrap()
            .changed
    );
    assert_eq!(server.requests(), 1);
    input.package_id = "package-2".into();
    let failure = client.resize_load_balancer(&ctx, input).await.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    let heads = server.heads();
    assert_eq!(heads.len(), 5);
    assert!(heads[3].starts_with(b"POST /billing/v1/price "));
    assert!(heads[4].starts_with(b"PUT /regional/v2/proj-1/loadBalancers/lb-1/resize "));
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "sdk-matcher.md specifies ASCII-folded hexadecimal credentials"
)]
async fn regression_import_screens_hex_passphrase_in_metadata_and_error_code() {
    let encoded = data_encoding::HEXLOWER.encode(PASSPHRASE.as_bytes());
    let mixed_case = encoded.replacen('f', "F", 1);
    assert!(mixed_case != encoded && mixed_case != encoded.to_ascii_uppercase());
    for value in [mixed_case, encoded.to_ascii_uppercase(), encoded] {
        let subject = format!("before-{value}-after");
        let code = format!("error-{value}-rejected");
        let server = Server::start(vec![
            response(
                "201 Created",
                serde_json::json!({"data": {"uuid": "cert-1", "subject": subject}}).to_string(),
            ),
            response(
                "400 Bad Request",
                serde_json::json!({"code": code}).to_string(),
            ),
            response("400 Bad Request", r#"{"code":"ToyRefusal"}"#),
        ]);
        let client = client(&server, CANARY);
        let (ctx, _) = RequestContext::new();
        let output = client.import_certificate(&ctx, tls_input()).await.unwrap();
        let reflected = client
            .import_certificate(&ctx, tls_input())
            .await
            .unwrap_err();
        let safe = client
            .import_certificate(&ctx, tls_input())
            .await
            .unwrap_err();
        let reflected = reflected.error().api_error().unwrap();
        assert_eq!(
            (
                output.certificate.subject == "<redacted>",
                !reflected.code().contains(&value)
            ),
            (true, true),
            "expected both the subject and the error code to withhold the passphrase"
        );
        assert_eq!(safe.error().api_error().unwrap().code(), "ToyRefusal");
    }
}

#[tokio::test]
async fn regression_import_allows_base64_shared_by_public_certificate_and_key() {
    let server = Server::start(vec![response(
        "201 Created",
        r#"{"data":{"uuid":"cert-1"}}"#,
    )]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let mut input = tls_input();
    input.certificate =
        "-----BEGIN CERTIFICATE-----\nY2VydGZpeHR1cmU0\ndG95LWtleQ==\n-----END CERTIFICATE-----\n"
            .into();
    input.certificate_chain = input.certificate.clone();
    let mut wrong_file = input.clone();
    wrong_file.certificate = KEY.into();
    let rejected = client
        .import_certificate(&ctx, wrong_file)
        .await
        .unwrap_err();
    assert_eq!(rejected.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
    assert!(client.import_certificate(&ctx, input).await.is_ok());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn regression_create_quote_sends_exact_priced_fields_and_go_defaults() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("202 Accepted", r#"{"uuid":"lb-1"}"#),
    ]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    client
        .quote_create_load_balancer(&ctx, create())
        .await
        .unwrap();
    client.create_load_balancer(&ctx, create()).await.unwrap();
    let expected = serde_json::json!({"resourceType":"load-balancer","action":"create","resourceInfo":{
        "packageId":"package-1","zoneId":"zone-1","isBuyMorePoc":false,"period":1,"isPoc":false
    }});
    assert_eq!(server.requests(), 3);
    for (head, body) in server.heads().iter().zip(server.bodies()).take(2) {
        assert!(head.starts_with(b"POST /billing/v1/price "));
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body, expected);
    }
}

#[tokio::test]
async fn regression_resize_no_wait_rejects_foreign_id_and_accepts_empty_acknowledgement() {
    let server = Server::start(
        [r#"{"uuid":"lb-other"}"#, "", r#"{"uuid":"lb-1"}"#]
            .into_iter()
            .flat_map(resize_replies)
            .collect(),
    );
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let input = resize(true);
    let failure = client
        .resize_load_balancer(&ctx, input.clone())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    for _ in 0..2 {
        let output = client
            .resize_load_balancer(&ctx, input.clone())
            .await
            .unwrap();
        assert!(output.changed);
        assert_eq!(output.load_balancer.uuid, "lb-1");
        assert_eq!(output.load_balancer.package_id, "package-2");
    }
    assert_eq!(server.requests(), 12);
}

#[tokio::test]
async fn regression_paid_load_balancers_require_strict_go_ids_before_io() {
    let server = Server::start(vec![]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    for input in [
        CreateLoadBalancerInput {
            package_id: "package_1".into(),
            ..create()
        },
        CreateLoadBalancerInput {
            subnet_id: "subnet_1".into(),
            ..create()
        },
    ] {
        let error = client
            .create_load_balancer(&ctx, input.clone())
            .await
            .unwrap_err();
        assert_eq!(error.error().class(), ErrorClass::InvalidInput);
        assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(
            client
                .quote_create_load_balancer(&ctx, input)
                .await
                .unwrap_err()
                .error()
                .class(),
            ErrorClass::InvalidInput
        );
    }
    let input = ResizeLoadBalancerInput {
        package_id: "package_2".into(),
        ..resize(true)
    };
    let error = client
        .resize_load_balancer(&ctx, input.clone())
        .await
        .unwrap_err();
    assert_eq!(error.error().class(), ErrorClass::InvalidInput);
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(
        client
            .quote_resize_load_balancer(&ctx, input)
            .await
            .unwrap_err()
            .error()
            .class(),
        ErrorClass::InvalidInput
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn regression_resize_error_status_precedes_the_confirmation_package_requirement() {
    let mut replies = Vec::new();
    for confirmation in [
        r#"{"data":{"uuid":"lb-1","progressStatus":"ERROR"}}"#,
        r#"{"data":{"uuid":"lb-1","progressStatus":"CREATED"}}"#,
    ] {
        replies.extend(resize_replies(""));
        replies.push(response("200 OK", confirmation));
    }
    let server = Server::start(replies);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    for class in [ErrorClass::Failed, ErrorClass::NotSettled] {
        let error = client
            .resize_load_balancer(&ctx, resize(false))
            .await
            .unwrap_err();
        assert_eq!(error.error().class(), class);
        assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    }
    assert_eq!(server.requests(), 10);
}

#[tokio::test]
async fn resize_refuses_reflected_readiness_before_quote() {
    let current = r#"{"data":{"uuid":"lb-1","packageId":"package-1","progressStatus":"CREATED","description":"toy-resize-token"}}"#;
    let server = Server::start(vec![
        response("200 OK", current),
        response("200 OK", current),
    ]);
    let client = client(&server, "toy-resize-token");
    let failure = client
        .resize_load_balancer(&RequestContext::new().0, resize(true))
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

fn resize(no_wait: bool) -> ResizeLoadBalancerInput {
    ResizeLoadBalancerInput {
        load_balancer_id: "lb-1".into(),
        package_id: "package-2".into(),
        no_wait,
        ..Default::default()
    }
}

fn resize_replies(acknowledgement: &str) -> [Response; 4] {
    let current = r#"{"data":{"uuid":"lb-1","packageId":"package-1","progressStatus":"CREATED"}}"#;
    [
        response("200 OK", current),
        response("200 OK", current),
        response("200 OK", r#"{"optimumPrice":-3}"#),
        response("202 Accepted", acknowledgement),
    ]
}

#[tokio::test]
async fn price_guard_and_quote_keep_the_screened_peer_refusal() {
    let refused = r#"{"code":"QuoteRefused","message":"package is not orderable"}"#;
    let server = Server::start(vec![
        response("400 Bad Request", refused),
        response("400 Bad Request", refused),
    ]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let guard = client
        .create_load_balancer(&ctx, create())
        .await
        .unwrap_err();
    assert_eq!(guard.write_dispatch(), WriteDispatch::NotSent);
    let api = guard.error().api_error().unwrap();
    assert_eq!(api.code(), "QuoteRefused");
    assert_eq!(api.message(), "package is not orderable");
    let quote = client
        .quote_create_load_balancer(&ctx, create())
        .await
        .unwrap_err();
    let api = quote.error().api_error().unwrap();
    assert_eq!(api.code(), "QuoteRefused");
    assert_eq!(api.message(), "package is not orderable");
}

pub(super) fn redirect() -> Response {
    let body = r#"{"message":"moved elsewhere"}"#;
    Response::Http {
        status: "302 Found".into(),
        headers: vec![
            ("Location".into(), "/other".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.as_bytes().to_vec(),
    }
}

pub(super) fn assert_reported_redirect(failure: &crate::Failure<impl Sized>) {
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(302));
    assert_eq!(api.message(), "moved elsewhere");
}

#[tokio::test]
async fn create_reports_the_redirect_status_and_message() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        redirect(),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server, CANARY)
        .create_load_balancer(&ctx, create())
        .await
        .unwrap_err();
    assert_reported_redirect(&failure);
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn resize_reports_the_redirect_status_and_message() {
    let mut replies: Vec<Response> = resize_replies("").into_iter().take(3).collect();
    replies.push(redirect());
    let server = Server::start(replies);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server, CANARY)
        .resize_load_balancer(&ctx, resize(true))
        .await
        .unwrap_err();
    assert_reported_redirect(&failure);
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn resize_ignores_busy_text_that_reflects_a_bearer() {
    let mut replies: Vec<_> = resize_replies("").into_iter().take(3).collect();
    replies.push(response(
        "409 Conflict",
        r#"{"message":"load balancer is updating: toy%2Dsecret"}"#,
    ));
    let server = Server::start(replies);
    let failure = client(&server, CANARY)
        .resize_load_balancer(&RequestContext::new().0, resize(true))
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .detail::<crate::loadbalancer::ResourceBusy>()
            .is_none()
    );
    assert_eq!(failure.error().api_error().unwrap().status(), Some(409));
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn load_balancer_creation_reports_oversized_404_as_unconfirmed() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("202 Accepted", r#"{"uuid":"lb-1"}"#),
        Server::oversized("404 Not Found"),
        lb_status("CREATED"),
    ]);
    let (ctx, _) = RequestContext::new();
    let interval = std::time::Duration::from_secs(10);
    let clock = crate::testing::clock_advancing_on_sleep(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        interval,
    );
    let client = client_with_options(
        &server,
        CANARY,
        ConfigOptions::default().with_clock(std::sync::Arc::new(clock)),
    );
    let result = client
        .create_load_balancer(
            &ctx,
            CreateLoadBalancerInput {
                no_wait: false,
                ..create()
            },
        )
        .await;
    let failure = result.unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(
        failure.error().http_status(),
        Some(http::StatusCode::NOT_FOUND)
    );
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn load_balancer_creation_polls_again_after_a_complete_404() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("202 Accepted", r#"{"uuid":"lb-1"}"#),
        response("404 Not Found", "{}"),
        lb_status("CREATED"),
    ]);
    let clock = crate::testing::clock_advancing_on_sleep(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        std::time::Duration::from_secs(10),
    );
    let client = client_with_options(
        &server,
        CANARY,
        ConfigOptions::default().with_clock(std::sync::Arc::new(clock)),
    );
    let input = CreateLoadBalancerInput {
        no_wait: false,
        ..create()
    };
    let output = client
        .create_load_balancer(&RequestContext::new().0, input)
        .await
        .unwrap();
    assert_eq!(output.load_balancer.uuid, "lb-1");
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn paid_create_with_empty_uuid_keeps_the_go_diagnostic() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("202 Accepted", r#"{"uuid":""}"#),
    ]);
    let failure = client(&server, CANARY)
        .create_load_balancer(&RequestContext::new().0, create())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 2);
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(202));
    assert_eq!(
        api.message(),
        "create response had no id; the resource may exist, check with list-load-balancers --name and match the name exactly"
    );
}

#[tokio::test]
async fn paid_create_checks_the_whole_acknowledgement_before_using_uuid() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("202 Accepted", r#"{"uuid":"lb-1","ignored":"toy-secret"}"#),
    ]);
    let failure = client(&server, CANARY)
        .create_load_balancer(&RequestContext::new().0, create())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn paid_create_rechecks_the_acknowledgement_before_confirming() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        response(
            "202 Accepted",
            r#"{"uuid":"lb-1","unknown":"confirmation-bearer"}"#,
        ),
        lb_status("CREATED"),
    ]);
    let mut input = create();
    input.no_wait = false;
    let failure = super::receipt_fixtures::rotating_client(&server, 2)
        .create_load_balancer(&RequestContext::new().0, input)
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn certificate_import_withholds_short_encoded_bearer_in_id() {
    let server = Server::start(vec![response(
        "201 Created",
        r#"{"data":{"uuid":"prefixYWJjsuffix","name":"ordinary"}}"#,
    )]);
    let failure = client(&server, "abc")
        .import_certificate(&RequestContext::new().0, tls_input())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn certificate_import_refuses_transport_credential_in_acknowledgement() {
    let server = Server::start(vec![response(
        "201 Created",
        r#"{"data":{"uuid":"cert-1","name":"toy-secret"}}"#,
    )]);
    let failure = client(&server, CANARY)
        .import_certificate(&RequestContext::new().0, tls_input())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn paid_lb_malformed_acknowledgement_keeps_decode_detail() {
    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("202 Accepted", "{"),
    ]);
    let failure = client(&server, CANARY)
        .create_load_balancer(&RequestContext::new().0, create())
        .await
        .unwrap_err();
    assert_eq!(failure.error().api_error().unwrap().status(), None);
    assert_eq!(
        failure.error().detail::<crate::loadbalancer::DecodeError>(),
        Some(&crate::loadbalancer::DecodeError::MalformedJson)
    );
}
