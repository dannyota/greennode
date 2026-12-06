use super::*;

async fn certificate_failure_checks_inventory(dispatched: bool, no_response: bool) {
    let mut replies = Vec::new();
    if dispatched {
        replies.push(response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#));
    }
    if no_response {
        replies.extend((0..4).map(|_| Response::Close));
    } else {
        replies.push(response("403 Forbidden", r#"{"message":"denied"}"#));
    }
    replies.push(response(
        "200 OK",
        r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#,
    ));
    let server = Server::start(replies);
    let failure = client_with_options(
        &server,
        CANARY,
        ConfigOptions::default().with_clock(crate::testing::retry_clock()),
    )
    .delete_certificate(
        &RequestContext::new().0,
        DeleteCertificateInput {
            certificate_id: "cert-1".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotFound));
    assert_eq!(
        failure.write_dispatch(),
        if dispatched {
            WriteDispatch::MayHaveBeenSent
        } else {
            WriteDispatch::NotSent
        }
    );
    let heads = server.heads();
    assert_eq!(
        heads.len(),
        2 + usize::from(dispatched) + 3 * usize::from(no_response)
    );
    assert!(
        heads
            .last()
            .unwrap()
            .starts_with(b"GET /regional/v2/proj-1/cas?name=&page=1&size=10000 ")
    );
}

#[tokio::test]
async fn certificate_preread_403_checks_inventory() {
    certificate_failure_checks_inventory(false, false).await;
}

#[tokio::test]
async fn certificate_delete_403_checks_inventory() {
    certificate_failure_checks_inventory(true, false).await;
}

#[tokio::test]
async fn certificate_preread_no_response_checks_inventory() {
    certificate_failure_checks_inventory(false, true).await;
}

#[tokio::test]
async fn certificate_delete_no_response_checks_inventory() {
    certificate_failure_checks_inventory(true, true).await;
}

#[tokio::test]
async fn certificate_failed_reply_is_rechecked_before_inventory() {
    for dispatched in [false, true] {
        let mut replies = Vec::new();
        if dispatched {
            replies.push(response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#));
        }
        replies.push(response(
            "403 Forbidden",
            r#"{"note":"confirmation-bearer"}"#,
        ));
        replies.push(response(
            "200 OK",
            r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#,
        ));
        let server = Server::start(replies);
        let failure =
            super::receipt_fixtures::rotating_client(&server, 1 + usize::from(dispatched))
                .delete_certificate(
                    &RequestContext::new().0,
                    DeleteCertificateInput {
                        certificate_id: "cert-1".into(),
                    },
                )
                .await
                .unwrap_err();
        assert!(!failure.error().has_class(ErrorClass::NotFound));
        assert!(failure.error().has_class(ErrorClass::PermissionDenied));
        assert_eq!(
            failure.write_dispatch(),
            if dispatched {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotSent
            }
        );
        assert_eq!(server.requests(), 1 + usize::from(dispatched));
        assert!(!format!("{failure:?}").contains("confirmation-bearer"));
    }
}

#[tokio::test]
async fn certificate_clean_failure_needs_complete_inventory() {
    for dispatched in [false, true] {
        let mut replies = Vec::new();
        if dispatched {
            replies.push(response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#));
        }
        replies.push(response("403 Forbidden", r#"{"message":"denied"}"#));
        replies.push(response(
            "200 OK",
            r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":2,"totalItem":3}"#,
        ));
        let server = Server::start(replies);
        let failure = client(&server, CANARY)
            .delete_certificate(
                &RequestContext::new().0,
                DeleteCertificateInput {
                    certificate_id: "cert-1".into(),
                },
            )
            .await
            .unwrap_err();
        assert!(!failure.error().has_class(ErrorClass::NotFound));
        assert_eq!(
            failure
                .error()
                .api_error()
                .and_then(crate::ApiError::status),
            Some(403)
        );
        assert_eq!(server.requests(), 2 + usize::from(dispatched));
    }
}

#[tokio::test]
async fn certificate_delete_redirect_stops_before_inventory() {
    let server = Server::start(vec![
        response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#),
        Response::Http {
            status: "307 Temporary Redirect".into(),
            headers: vec![
                ("Location".into(), "/other".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
        response(
            "200 OK",
            r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#,
        ),
    ]);
    let failure = client(&server, CANARY)
        .delete_certificate(
            &RequestContext::new().0,
            DeleteCertificateInput {
                certificate_id: "cert-1".into(),
            },
        )
        .await
        .unwrap_err();
    assert!(!failure.error().has_class(ErrorClass::NotFound));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn certificate_reflected_inventory_never_proves_absence() {
    for dispatched in [false, true] {
        let mut replies = Vec::new();
        if dispatched {
            replies.push(response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#));
        }
        replies.push(response("403 Forbidden", r#"{"message":"denied"}"#));
        replies.push(response("200 OK", r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0,"note":"confirmation-bearer"}"#));
        let server = Server::start(replies);
        let failure =
            super::receipt_fixtures::rotating_client(&server, 1 + usize::from(dispatched))
                .delete_certificate(
                    &RequestContext::new().0,
                    DeleteCertificateInput {
                        certificate_id: "cert-1".into(),
                    },
                )
                .await
                .unwrap_err();
        assert!(!failure.error().has_class(ErrorClass::NotFound));
        assert_eq!(server.requests(), 2 + usize::from(dispatched));
        assert!(!format!("{failure:?}").contains("confirmation-bearer"));
    }
}

#[tokio::test]
async fn certificate_inventory_admission_refusal_preserves_delete_error() {
    let server = Server::start(vec![
        response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#),
        response(
            "500 Internal Server Error",
            r#"{"message":"confirmation-bearer"}"#,
        ),
        response(
            "200 OK",
            r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#,
        ),
    ]);
    let failure = super::receipt_fixtures::rotating_client(&server, 2)
        .delete_certificate(
            &RequestContext::new().0,
            DeleteCertificateInput {
                certificate_id: "cert-1".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        (
            server.requests(),
            failure
                .error()
                .api_error()
                .and_then(crate::ApiError::status),
            failure.write_dispatch()
        ),
        (2, Some(500), WriteDispatch::MayHaveBeenSent),
    );
    assert!(!failure.error().to_string().contains("confirmation-bearer"));
}

#[tokio::test]
async fn oversized_certificate_delete_failure_does_not_start_inventory() {
    let server = Server::start(vec![
        response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#),
        Server::oversized("500 Internal Server Error"),
        response(
            "200 OK",
            r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#,
        ),
    ]);
    let failure = client(&server, CANARY)
        .delete_certificate(
            &RequestContext::new().0,
            DeleteCertificateInput {
                certificate_id: "cert-1".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        (server.requests(), failure.write_dispatch()),
        (2, WriteDispatch::MayHaveBeenSent)
    );
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert_eq!(
        failure
            .error()
            .api_error()
            .and_then(crate::ApiError::status),
        Some(500)
    );
}

#[tokio::test]
async fn truncated_certificate_preflight_preserves_original_error() {
    for (status, observed) in [
        ("200 OK", http::StatusCode::OK),
        ("403 Forbidden", http::StatusCode::FORBIDDEN),
        (
            "500 Internal Server Error",
            http::StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        let response = format!("HTTP/1.1 {status}\r\nContent-Length: 9\r\n\r\n{{}}");
        let server = Server::start(vec![Response::RawClose(response.into_bytes())]);
        let failure = client(&server, CANARY)
            .delete_certificate(
                &RequestContext::new().0,
                DeleteCertificateInput {
                    certificate_id: "cert-1".into(),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 1);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(failure.error().class(), ErrorClass::Api);
        assert_eq!(failure.error().api_error().unwrap().code(), "");
        assert_eq!(failure.error().api_error().unwrap().status(), None);
        assert_eq!(failure.error().http_status(), Some(observed));
    }
}

#[tokio::test]
async fn certificate_preflight_redirect_stops_before_inventory() {
    let server = Server::start(vec![
        Response::Http {
            status: "307 Temporary Redirect".into(),
            headers: vec![
                ("Location".into(), "/other".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
        response(
            "200 OK",
            r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#,
        ),
    ]);
    let failure = client(&server, CANARY)
        .delete_certificate(
            &RequestContext::new().0,
            DeleteCertificateInput {
                certificate_id: "cert-1".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        (
            server.requests(),
            failure.error().class(),
            failure.write_dispatch()
        ),
        (1, ErrorClass::Api, WriteDispatch::NotSent),
    );
    assert_eq!(
        failure
            .error()
            .api_error()
            .and_then(crate::ApiError::status),
        None
    );
    assert!(server.heads()[0].starts_with(b"GET /regional/v2/proj-1/cas/cert-1 "));
}

#[tokio::test]
async fn certificate_preread_unclean_404_refuses_inventory_fallback() {
    certificate_unclean_404(false).await;
}

#[tokio::test]
async fn certificate_dispatched_delete_reconciles_unclean_404() {
    certificate_unclean_404(true).await;
}

async fn certificate_unclean_404(dispatched: bool) {
    for (refusal, reconciled, unclean) in [
        (response("404 Not Found", "{}"), false, false),
        (
            response("404 Not Found", r#"{"unknown":"toy-secret"}"#),
            true,
            true,
        ),
        (Server::oversized("404 Not Found"), true, true),
    ] {
        let mut replies = Vec::new();
        if dispatched {
            replies.push(response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#));
        }
        replies.extend([
            refusal,
            response(
                "200 OK",
                r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#,
            ),
        ]);
        let server = Server::start(replies);
        let failure = client(&server, CANARY)
            .delete_certificate(
                &RequestContext::new().0,
                DeleteCertificateInput {
                    certificate_id: "cert-1".into(),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            failure.write_dispatch(),
            if dispatched {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotSent
            }
        );
        assert_eq!(
            server.requests(),
            1 + usize::from(dispatched) + usize::from(reconciled && dispatched)
        );
        if unclean && !dispatched {
            assert_eq!(
                failure.error().api_error().unwrap().code(),
                "InvalidResponse"
            );
        } else {
            assert!(failure.error().has_class(ErrorClass::NotFound));
        }
    }
}

#[tokio::test]
async fn certificate_unclean_404_with_present_or_incomplete_inventory_stays_uncertain() {
    for inventory in [
        r#"{"listData":[{"uuid":"cert-1"}],"page":1,"pageSize":10000,"totalPage":1,"totalItem":1}"#,
        r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":2,"totalItem":3}"#,
    ] {
        let server = Server::start(vec![
            response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#),
            Server::oversized("404 Not Found"),
            response("200 OK", inventory),
        ]);
        let failure = client(&server, CANARY)
            .delete_certificate(
                &RequestContext::new().0,
                DeleteCertificateInput {
                    certificate_id: "cert-1".into(),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.error().has_identity(ErrorClass::NotSettled));
        assert!(!failure.error().has_identity(ErrorClass::NotFound));
        assert_eq!(
            failure
                .error()
                .detail::<crate::HttpStatus>()
                .map(|status| status.as_u16()),
            Some(404)
        );
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn certificate_inventory_redirect_preserves_unconfirmed_delete() {
    let server = Server::start(vec![
        response("200 OK", r#"{"uuid":"cert-1","inUse":false}"#),
        Server::oversized("404 Not Found"),
        Response::Http {
            status: "307 Temporary Redirect".into(),
            headers: vec![
                (
                    "Location".into(),
                    "/regional/v2/proj-1/cas?name=other".into(),
                ),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
        response(
            "200 OK",
            r#"{"listData":[{"uuid":"cert-1"}],"page":1,"pageSize":10000,"totalPage":1,"totalItem":1}"#,
        ),
    ]);
    let failure = client_with_options(
        &server,
        CANARY,
        ConfigOptions::default().with_clock(crate::testing::retry_clock()),
    )
    .delete_certificate(
        &RequestContext::new().0,
        DeleteCertificateInput {
            certificate_id: "cert-1".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert!(!failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(
        failure
            .error()
            .detail::<crate::HttpStatus>()
            .map(|status| status.as_u16()),
        Some(404)
    );
    assert_eq!(server.requests(), 3);
    assert!(server.heads()[2].starts_with(b"GET /regional/v2/proj-1/cas?name=&page=1&size=10000 "));
}

#[tokio::test]
async fn no_wait_load_balancer_delete_checks_discarded_transport_credentials() {
    let server = delete_fixture::server(vec![
        lb_status("CREATED"),
        response("202 Accepted", r#"{"ignored":"toy-secret"}"#),
    ]);
    let failure = delete_fixture::client(&server, CANARY)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    delete_fixture::assert_parent_requests(&server, true, false);
}

#[tokio::test]
async fn invalid_pem_types_are_absent_from_both_error_formats() {
    let server = Server::start(vec![]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let certificate = "-----BEGIN CERTIFICATE-----\nYQ==\n-----END CERTIFICATE-----\n";
    let wrong = "-----BEGIN TOY-PEM-----\nYQ==\n-----END TOY-PEM-----\n";
    for (field, expected) in [
        ("Certificate", "Certificate PEM CERTIFICATE blocks"),
        (
            "CertificateChain",
            "CertificateChain PEM CERTIFICATE blocks",
        ),
        (
            "PrivateKey",
            "PrivateKey a PEM block whose type ends in PRIVATE KEY",
        ),
    ] {
        let mut input =
            ImportCertificateInput::new("toy-certificate", CERTIFICATE_TYPE_TLS, certificate);
        match field {
            "Certificate" => input.certificate = wrong.into(),
            "CertificateChain" => input.certificate_chain = wrong.into(),
            _ => input.private_key = Secret::new(wrong),
        }
        let failure = client.import_certificate(&ctx, input).await.unwrap_err();
        assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
        let error = failure.error();
        assert_eq!(error.class(), ErrorClass::InvalidInput);
        assert!(!format!("{error}").contains("TOY-PEM"));
        assert!(!format!("{failure:?}").contains("TOY-PEM"));
        assert_eq!(
            error.api_error().unwrap().message(),
            format!("vngcloud: invalid input: loadbalancer.ImportCertificate requires {expected}")
        );
    }
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn opaque_load_balancer_delete_accepts_plain_text() {
    let server = delete_fixture::server(vec![
        lb_status("CREATED"),
        response("202 Accepted", "accepted"),
    ]);
    assert!(
        delete_fixture::client(&server, CANARY)
            .delete_load_balancer(&RequestContext::new().0, delete_input(true))
            .await
            .is_ok()
    );
    delete_fixture::assert_parent_requests(&server, true, false);
}
