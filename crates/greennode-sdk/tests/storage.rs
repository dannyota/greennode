#![cfg(feature = "test-support")]

use greennode_sdk::storage::{Client, ListProjectsInput, ListRegionsInput, ListS3KeysInput};
use greennode_sdk::testing::{Product, Response, Server, with_product_loopback};
use greennode_sdk::{Config, ConfigOptions, EndpointOverrides, ErrorClass, RequestContext, Secret};

const REGIONS: &str = include_str!("fixtures/storage/list_regions.json");
const PROJECTS: &str = include_str!("fixtures/storage/list_projects.json");
const KEYS: &str = include_str!("fixtures/storage/list_s3_keys.json");

fn response(body: &str) -> Response {
    status_response("200 OK", body)
}

fn status_response(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.as_bytes().to_vec(),
    }
}

fn client(server: &Server) -> Client {
    client_with_token(server, "toy-storage-token")
}

fn client_with_token(server: &Server, token: &str) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new(token))
        .with_endpoint_overrides(EndpointOverrides {
            storage: Some(server.origin.clone()),
            ..Default::default()
        });
    Client::new(&Config::new(with_product_loopback(Product::Storage, options, server)).unwrap())
}

#[tokio::test]
async fn storage_regions_projects_and_keys_route_and_decode() {
    let server = Server::start(vec![
        response(REGIONS),
        response(REGIONS),
        response(PROJECTS),
        response(KEYS),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let regions = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap();
    assert_eq!(regions.items.len(), 2);
    let projects = client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap();
    assert_eq!(projects.items[0].region_id, "region-id-2");
    let keys = client
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap();
    assert_eq!(keys.items.len(), 2);
    let heads = server.heads();
    assert!(heads[0].starts_with(b"GET /internal/v1/regions "));
    assert!(heads[1].starts_with(b"GET /internal/v1/regions "));
    assert!(heads[2].starts_with(b"GET /internal/v1/projects "));
    assert!(heads[3].starts_with(b"GET /internal/v1/users/s3_keys?projectId=project-1 "));
    for head in &heads[2..] {
        let head = greennode_sdk::go_case::go_lower(&String::from_utf8_lossy(head));
        assert!(head.contains("\r\nregion: region-id-2\r\n"));
        assert!(head.contains("\r\nregion_id: region-id-2\r\n"));
    }
}

#[tokio::test]
async fn http_errors_normalize_unrelated_utf8_and_reject_colliding_fields() {
    let bodies = [
        b"{\"code\":\"E1\",\"other\":\"\xff\"}".to_vec(),
        br#"{"code":"E1","CODE":"E2"}"#.to_vec(),
        br#"[{"code":"E3"}]"#.to_vec(),
    ];
    let server = Server::start(
        bodies
            .into_iter()
            .map(|body| Response::Http {
                status: "400 Bad Request".into(),
                headers: vec![("Content-Length".into(), body.len().to_string())],
                body,
            })
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let first = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    assert_eq!(first.error().api_error().unwrap().code(), "E1");
    let second = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    assert_ne!(second.error().api_error().unwrap().code(), "E2");
    assert_ne!(second.error().api_error().unwrap().code(), "E1");
    let third = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    assert_eq!(third.error().api_error().unwrap().code(), "E3");
}

#[tokio::test]
async fn early_input_errors_screen_credentials() {
    let server = Server::start(Vec::new());
    let (ctx, _) = RequestContext::new();
    for project in ["", "bad/segment", "ProjectID"] {
        let failure = client_with_token(&server, "ProjectID")
            .list_s3_keys(&ctx, ListS3KeysInput::new(project))
            .await
            .unwrap_err();
        let api = failure.error().api_error().unwrap();
        assert!(!api.message().contains("ProjectID"));
        assert!(!api.code().contains("ProjectID"));
    }
    assert_eq!(server.requests(), 0);
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn rejected_service_account_screens_client_id_from_status() {
    let product = Server::start(Vec::new());
    let auth = Server::start(vec![status_response("401 Unauthorized", "")]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_endpoint_overrides(EndpointOverrides {
            storage: Some(product.origin.clone()),
            ..Default::default()
        })
        .with_service_account(greennode_sdk::ServiceAccountAuth::new(
            "401".into(),
            Secret::new("toy-secret"),
        ));
    let options =
        greennode_sdk::testing::with_product_loopback(Product::Storage, options, &product);
    let options = greennode_sdk::testing::with_service_account_loopback(options, &auth);
    let client = Client::new(&Config::new(options).unwrap());
    let (ctx, _) = RequestContext::new();
    let failure = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    assert_eq!(
        failure
            .error()
            .service_account_login_error()
            .unwrap()
            .status(),
        None
    );
}

#[cfg(not(debug_assertions))]
#[test]
fn service_account_fixture_is_refused_in_release() {
    let auth = Server::start(Vec::new());
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_service_account(greennode_sdk::ServiceAccountAuth::new(
            "toy-client".into(),
            Secret::new("toy-secret"),
        ));
    let options = greennode_sdk::testing::with_service_account_loopback(options, &auth);
    assert!(Config::new(options).is_err());
}

#[tokio::test]
async fn scalar_type_errors_do_not_claim_schema_ambiguity() {
    let server = Server::start(vec![response(
        r#"{"success":true,"datas":[{"status":"bad"}]}"#,
    )]);
    let (ctx, _) = RequestContext::new();
    let err = client(&server)
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    let api = err.error().api_error().unwrap();
    assert!(api.code().is_empty());
    assert!(api.message().is_empty());
}

#[tokio::test]
async fn catalog_identity_collision_has_discovery_error() {
    let body = r#"{"success":true,"datas":[{"regionId":"r1","regionName":"HCM04"},{"regionId":"r2","regionName":"hcm04"}]}"#;
    let server = Server::start(vec![response(body)]);
    let (ctx, _) = RequestContext::new();
    let err = client(&server)
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap_err();
    let api = err.error().api_error().unwrap();
    assert_eq!(api.code(), "InvalidResponse");
    assert_eq!(api.message(), "invalid discovery response; body withheld");
}

#[tokio::test]
async fn region_catalog_envelope_errors_keep_their_distinct_codes() {
    for (body, code, operation) in [
        ("null", "EmptyResponse", "storage.ListRegions"),
        (
            r#"{"success":true,"ISNEXT":false}"#,
            "InvalidResponse",
            "storage.ListProjects",
        ),
        (
            r#"{"success":true,"isNext":false,"ISNEXT":false}"#,
            "InvalidResponse",
            "storage.ListProjects",
        ),
        (
            r#"{"success":true,"isNext":null}"#,
            "",
            "storage.ListProjects",
        ),
    ] {
        let server = Server::start(vec![response(body)]);
        let (ctx, _) = RequestContext::new();
        let err = client(&server)
            .list_projects(&ctx, ListProjectsInput::default())
            .await
            .unwrap_err();
        let api = err.error().api_error().unwrap();
        assert_eq!(api.code(), code);
        assert_eq!(api.operation(), operation);
    }
}

#[tokio::test]
async fn incomplete_or_ambiguous_region_catalog_is_never_cached() {
    let server = Server::start(vec![
        response(
            r#"{"success":true,"isNext":true,"datas":[{"regionId":"r1","regionName":"HCM04"}]}"#,
        ),
        response(
            r#"{"success":true,"datas":[{"regionId":"r1","regionName":"HCM04"},{"regionId":"r2","regionName":"hcm04"}]}"#,
        ),
        response(REGIONS),
        response(PROJECTS),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    for _ in 0..2 {
        assert!(
            client
                .list_projects(&ctx, ListProjectsInput::default())
                .await
                .is_err()
        );
    }
    assert!(
        client
            .list_projects(&ctx, ListProjectsInput::default())
            .await
            .is_ok()
    );
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn key_inventory_accepts_clean_rows_under_shared_work_budget() {
    let rows = std::iter::once(format!(r#"{{"secretKey":"{}"}}"#, "x".repeat(32_000)))
        .chain(std::iter::repeat_n("{}".to_owned(), 400))
        .collect::<Vec<_>>()
        .join(",");
    let body = format!(r#"{{"success":true,"datas":[{rows}]}}"#);
    let server = Server::start(vec![response(REGIONS), response(&body)]);
    let (ctx, _) = RequestContext::new();
    let result = client(&server)
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await;
    assert_eq!(result.unwrap().items.len(), 401);
}

#[tokio::test]
async fn key_list_refuses_reflected_issued_secret() {
    let server = Server::start(vec![
        response(REGIONS),
        response(
            r#"{"success":true,"datas":[{"accessKey":"toy-issued-key","secretKey":"toy-issued-key"}]}"#,
        ),
    ]);
    let (ctx, _) = RequestContext::new();
    let error = client(&server)
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap_err();
    assert_eq!(error.error().api_error().unwrap().code(), "InvalidResponse");
    assert!(!error.error().to_string().contains("toy-issued-key"));
}

#[tokio::test]
async fn scoped_reads_accept_catalog_id_and_empty_shapes() {
    let server = Server::start(vec![
        response(REGIONS),
        response(include_str!("fixtures/storage/list_projects_empty.json")),
        response(include_str!("fixtures/storage/list_s3_keys_empty.json")),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let projects = client
        .list_projects(
            &ctx,
            ListProjectsInput {
                region: "REGION-ID-2".into(),
            },
        )
        .await
        .unwrap();
    assert!(projects.items.is_empty());
    let keys = client
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap();
    assert!(keys.items.is_empty());
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn storage_catalog_indexes_unicode_names_using_go_uppercase() {
    let server = Server::start(vec![
        response(
            r#"{"success":true,"datas":[{"regionId":"r1","regionName":"straße"},{"regionId":"r2","regionName":"STRASSE"}]}"#,
        ),
        response(PROJECTS),
        response(PROJECTS),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    for region in ["straße", "strasse"] {
        let input = ListProjectsInput {
            region: region.into(),
        };
        assert!(client.list_projects(&ctx, input).await.is_ok());
    }
    let heads = server.heads();
    assert_eq!(heads.len(), 3);
    assert!(String::from_utf8_lossy(&heads[1]).contains("region: r1\r\n"));
    assert!(String::from_utf8_lossy(&heads[2]).contains("region: r2\r\n"));
}

#[tokio::test]
async fn storage_catalog_rejects_pagination_using_go_lowercase() {
    let server = Server::start(vec![
        response(
            r#"{"success":true,"datas":[{"regionId":"r1","regionName":"HCM04"}],"pagİnation":{}}"#,
        ),
        response(REGIONS),
        response(PROJECTS),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let failure = client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().message(),
        "list has unsupported pagination"
    );
    assert_eq!(server.requests(), 1);
    assert!(
        client
            .list_projects(&ctx, ListProjectsInput::default())
            .await
            .is_ok()
    );
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn storage_envelope_refusal_exposes_safe_status_and_provider_code() {
    let server = Server::start(vec![response(include_str!(
        "fixtures/storage/error_envelope.json"
    ))]);
    let (ctx, _) = RequestContext::new();
    let error = client(&server)
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    assert_eq!(error.error().class(), ErrorClass::Api);
    let api = error.error().api_error().unwrap();
    assert_eq!(api.status(), Some(200));
    assert_eq!(api.code(), "114");
    assert_eq!(api.message(), "<message>");
}

#[tokio::test]
async fn storage_envelope_identity_requires_a_clean_direct_reply() {
    let server = Server::start(vec![
        response(r#"{"success":false,"code":404,"errorMsg":"storage project missing"}"#),
        response(r#"{"success":false,"code":404,"errorMsg":"toy-storage-token"}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    for clean in [true, false] {
        let failure = client
            .list_regions(&ctx, ListRegionsInput {})
            .await
            .unwrap_err();
        let error = failure.error();
        assert_eq!(error.has_class(ErrorClass::NotFound), clean);
        assert_eq!(error.api_error().unwrap().code(), "404");
        assert!(!greennode_sdk::confirms_absence(
            error,
            "storage.ListRegions",
            "GET",
            "internal/v1/regions"
        ));
    }
}

#[tokio::test]
async fn output_lists_ignore_lone_aliases_and_refuse_collisions() {
    let server = Server::start(vec![
        response(r#"{"success":true,"DATAS":[{"regionId":"r1"}]}"#),
        response(r#"{"success":true,"datas":[],"DATAS":[]}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    assert!(
        client
            .list_regions(&ctx, ListRegionsInput {})
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let error = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    assert_eq!(error.error().api_error().unwrap().code(), "InvalidResponse");
}

#[tokio::test]
async fn key_metadata_checks_go_serialized_field_names_before_classifying() {
    let server = Server::start(vec![
        response(REGIONS),
        response(r#"{"success":false,"code":404,"datas":[{"secretKey":"userKeyId"}]}"#),
        response(r#"{"success":false,"code":404,"datas":[{"secretKey":"\",\"accessKey\":"}]}"#),
        response(r#"{"success":false,"datas":[{"secretKey":"null"}]}"#),
        response(r#"{"success":false,"code":404,"datas":[{"secretKey":"toy-unrelated-key"}]}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    for (code, not_found) in [
        ("InvalidResponse", false),
        ("InvalidResponse", false),
        ("InvalidResponse", false),
        ("404", true),
    ] {
        let failure = client
            .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
            .await
            .unwrap_err();
        assert_eq!(failure.error().api_error().unwrap().code(), code);
        assert_eq!(failure.error().has_class(ErrorClass::NotFound), not_found);
    }
}

#[tokio::test]
async fn key_code_html_escaping_is_screened_before_acceptance() {
    let server = Server::start(vec![
        response(REGIONS),
        response(r#"{"success":true,"code":"<widget>","datas":[{"secretKey":"u003cwidget"}]}"#),
        response(
            r#"{"success":true,"code":"<widget>","datas":[{"secretKey":"toy-unrelated-key"}]}"#,
        ),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let failure = client
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .api_error()
            .is_some_and(|api| api.code() == "InvalidResponse")
    );
    assert!(
        client
            .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn compacted_key_code_is_screened_before_classifying() {
    let server = Server::start(vec![
        response(REGIONS),
        response(r#"{"success":false,"code":[14 , 27],"datas":[{"secretKey":"14,27"}]}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .api_error()
            .is_some_and(|api| api.code() == "InvalidResponse")
    );
}

#[tokio::test]
async fn key_read_uses_a_non_null_container_when_the_other_is_null() {
    let server = Server::start(vec![
        response(REGIONS),
        response(r#"{"success":true,"datas":null,"data":[{"userKeyId":"key-a"}]}"#),
        response(r#"{"success":true,"data":null,"datas":[{"userKeyId":"key-b"}]}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    for id in ["key-a", "key-b"] {
        let output = client
            .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
            .await
            .unwrap();
        assert_eq!(output.items.len(), 1);
        assert!(output.items[0].user_key_id == id);
    }
}

#[tokio::test]
async fn key_read_refuses_ambiguous_secret_containers_before_errors_or_output() {
    for body in [
        r#"{"success":false,"datas":[],"data":[{"secretKey":"toy-issued-key"}],"errorMsg":"toy-issued-key"}"#,
        r#"{"success":false,"DATAS":[{"secretKey":"toy-issued-key"}],"errorMsg":"toy-issued-key"}"#,
    ] {
        let server = Server::start(vec![response(REGIONS), response(body)]);
        let (ctx, _) = RequestContext::new();
        let failure = client(&server)
            .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
            .await
            .unwrap_err();
        let api = failure.error().api_error().unwrap();
        assert_eq!(api.code(), "InvalidResponse");
        assert!(!api.message().contains("toy-issued-key"));
    }
}

#[tokio::test]
async fn key_read_rejects_encoded_numbers() {
    let body = r#"{"success":true,"datas":[{"status":4142,"secretKey":"AB"}]}"#;
    let server = Server::start(vec![response(REGIONS), response(body)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn key_inventory_honors_shared_received_secret_limit() {
    for count in [256, 257] {
        let body = serde_json::json!({"success":true,"datas":(0..count).map(|i| serde_json::json!({"secretKey":format!("toy-issued-{i}")})).collect::<Vec<_>>()}).to_string();
        let server = Server::start(vec![response(REGIONS), response(&body)]);
        let (ctx, _) = RequestContext::new();
        let result = client(&server)
            .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
            .await;
        if count == 256 {
            let output = result.unwrap();
            assert_eq!(output.items.len(), count);
            assert!(output.items.iter().all(|row| row == &Default::default()));
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.error().class(), ErrorClass::Api);
            let api = failure.error().api_error().unwrap();
            assert!(api.code().is_empty());
            assert!(api.message().is_empty());
            assert!(failure.error().is_credential_exhaustion());
            assert!(failure.partial().is_none());
        }
    }
}

#[tokio::test]
async fn key_read_keeps_null_elements_as_zero_valued_rows() {
    let server = Server::start(vec![
        response(REGIONS),
        response(r#"{"success":true,"datas":[null]}"#),
        response("null"),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let output = client
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap();
    assert_eq!(output.items, [greennode_sdk::storage::S3Key::default()]);
    let failure = client
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.error().api_error().unwrap().code(), "EmptyResponse");
}

#[tokio::test]
async fn refusal_checks_untruncated_message_and_preserves_numeric_tokens() {
    let message = format!("{}{}", "x".repeat(252), "toy-storage-token");
    let body = serde_json::json!({"success":false,"code":-7,"errorMsg":message}).to_string();
    let server = Server::start(vec![
        response(&body),
        response(r#"{"success":false,"code":1.3e2}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let failure = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.code(), "-7");
    assert!(!api.message().contains("toy-"));
    let failure = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.code(), "1.3e2");
    assert!(api.message().is_empty());
}

#[tokio::test]
async fn authenticated_http_error_uses_restricted_body_and_keys_keep_statusless_transport() {
    let server = Server::start(vec![
        status_response(
            "400 Bad Request",
            r#"{"error":"unexpected alias","detail":"internal data"}"#,
        ),
        response(REGIONS),
        Response::RawClose(
            b"HTTP/1.1 200 OK
Content-Length: 90

{"
            .to_vec(),
        ),
        Response::RawClose(
            b"HTTP/1.1 200 OK
Content-Length: 90

{"
            .to_vec(),
        ),
        Response::RawClose(
            b"HTTP/1.1 200 OK
Content-Length: 90

{"
            .to_vec(),
        ),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let failure = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().message(),
        "Bad Request"
    );
    let failure = client
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), None);
    assert_ne!(api.message(), "key response withheld");
}

#[tokio::test]
async fn key_http_refusal_keeps_the_status_fallback_code() {
    let server = Server::start(vec![
        response(REGIONS),
        status_response(
            "400 Bad Request",
            r#"{"code":"UNKNOWN_CODE","message":"untrusted key response"}"#,
        ),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .list_s3_keys(&ctx, ListS3KeysInput::new("project-1"))
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(400));
    assert_eq!(api.code(), "BadRequest");
    assert_eq!(api.message(), "key response withheld");
}

#[tokio::test]
async fn public_region_and_project_rows_keep_redacted_identifiers() {
    let server = Server::start(vec![
        response(r#"{"success":true,"datas":[{"regionId":"toy-storage-token"}]}"#),
        response(REGIONS),
        response(r#"{"success":true,"datas":[{"projectId":"toy-storage-token"}]}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let regions = client
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap();
    assert!(
        regions.items[0].id == "<redacted>",
        "region ID was not redacted"
    );
    let projects = client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap();
    assert!(
        projects.items[0].id == "<redacted>",
        "project ID was not redacted"
    );
}

#[tokio::test]
async fn catalog_validates_pagination_before_refusal_and_checks_entire_region_row() {
    let invalid_header = serde_json::json!({"success":true,"datas":[{"regionId":"x".repeat(129),"regionName":"HCM04"}]}).to_string();
    let server = Server::start(vec![
        response(r#"{"success":false,"isNext":"true","code":112}"#),
        response(r#"{"success":true,"datas":[{"regionName":"HCM04"}]}"#),
        response(
            r#"{"success":true,"datas":[{"regionId":"r1","regionName":"HCM04","status":"1"}]}"#,
        ),
        response(&invalid_header),
        response(REGIONS),
        response(PROJECTS),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let failure = client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.operation(), "storage.ListProjects");
    assert_eq!(api.message(), "list has invalid pagination");
    let failure = client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    for _ in 0..2 {
        assert!(
            client
                .list_projects(&ctx, ListProjectsInput::default())
                .await
                .is_err()
        );
    }
    assert!(
        client
            .list_projects(&ctx, ListProjectsInput::default())
            .await
            .is_ok()
    );
    assert_eq!(server.requests(), 6);
}

#[tokio::test]
async fn region_decoding_bounds_wire_bytes_before_unicode_replacement() {
    let mut body = br#"{"success":true,"datas":[{"regionName":"HCM04","unused":""#.to_vec();
    body.extend(std::iter::repeat_n(0xff, 3_000_000));
    body.extend_from_slice(br#""}]}"#);
    let response = Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body,
    };
    let server = Server::start(vec![response]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .list_regions(&ctx, ListRegionsInput {})
        .await
        .unwrap();
    assert_eq!(output.items[0].name, "HCM04");
}

use greennode_sdk::{CredentialsProvider, Error, Token};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct StorageRefresh(AtomicBool);

impl CredentialsProvider for StorageRefresh {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            Ok(Token::new(
                Secret::new(if self.0.load(Ordering::SeqCst) {
                    "abc"
                } else {
                    "toy-first"
                }),
                None,
            ))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async move {
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}

#[tokio::test]
async fn region_headers_refuse_encoded_refreshed_token_before_resend() {
    let regions =
        r#"{"success":true,"datas":[{"regionId":"prefixYWJjsuffix","regionName":"HCM04"}]}"#;
    let server = Server::start(vec![
        response(regions),
        status_response("401 Unauthorized", ""),
        response(PROJECTS),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(StorageRefresh(AtomicBool::new(false))))
        .with_endpoint_overrides(EndpointOverrides {
            storage: Some(server.origin.clone()),
            ..Default::default()
        });
    let client = Client::new(
        &Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap(),
    );
    let (ctx, _) = RequestContext::new();
    let failure = client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn storage_catalog_receipt_is_rechecked_before_a_scoped_retry() {
    let regions = r#"{"success":true,"datas":[{"regionId":"r1","regionName":"HCM04"},{"regionId":"r2","regionName":"HAN02","description":"prior abc receipt"}]}"#;
    let server = Server::start(vec![
        response(regions),
        status_response("401 Unauthorized", ""),
        response(PROJECTS),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(StorageRefresh(AtomicBool::new(false))))
        .with_endpoint_overrides(EndpointOverrides {
            storage: Some(server.origin.clone()),
            ..Default::default()
        });
    let client = Client::new(
        &Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap(),
    );
    let (ctx, _) = RequestContext::new();
    assert!(
        client
            .list_projects(&ctx, ListProjectsInput::default())
            .await
            .is_err()
    );
    assert_eq!(server.requests(), 2);
    assert!(
        client
            .list_projects(&ctx, ListProjectsInput::default())
            .await
            .is_err()
    );
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn project_rows_screen_encoded_numeric_ids_and_rendered_booleans() {
    for (token, body) in [
        ("AB", r#"{"success":true,"datas":[{"projectType":141423}]}"#),
        (
            "true",
            r#"{"success":true,"datas":[{"enableAutoRenew":true}]}"#,
        ),
    ] {
        let server = Server::start(vec![response(REGIONS), response(body)]);
        let (ctx, _) = RequestContext::new();
        let failure = client_with_token(&server, token)
            .list_projects(&ctx, ListProjectsInput::default())
            .await
            .unwrap_err();
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "InvalidResponse"
        );
    }
}

#[tokio::test]
async fn complete_region_guard_refuses_lone_aliases_and_distinguishes_malformed_shapes() {
    let server = Server::start(vec![
        response(r#"{"SUCCESS":true,"datas":[{"regionId":"r1","regionName":"HCM04"}]}"#),
        response(r#"{"success":true,"datas":{},"isNext":false}"#),
        response("{"),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    for (operation, code) in [
        ("storage.ListProjects", "InvalidResponse"),
        ("storage.ListProjects", ""),
        ("storage.ListRegions", "EmptyResponse"),
    ] {
        let failure = client
            .list_projects(&ctx, ListProjectsInput::default())
            .await
            .unwrap_err();
        let api = failure.error().api_error().unwrap();
        assert_eq!(api.operation(), operation);
        assert_eq!(api.code(), code);
    }
}

const PROJECT_TYPES: &str = include_str!("fixtures/storage/project_types.json");
const PURCHASE_TYPES: &str = include_str!("fixtures/storage/project_purchase_types.json");
const GOLD_QUOTE: &str = include_str!("fixtures/storage/project_quote_gold.json");
const ARCHIVE_QUOTE: &str = include_str!("fixtures/storage/project_quote_instant_archive.json");
const CATALOG_CONFIG: [&str; 4] = [
    include_str!("fixtures/storage/project_configuration_vos_billing_normal_min_quota.json"),
    include_str!("fixtures/storage/project_configuration_vos_billing_normal_max_quota.json"),
    include_str!("fixtures/storage/project_configuration_user_region_limit.json"),
    include_str!("fixtures/storage/project_configuration_enable_iam_checkout.json"),
];

fn catalog_replies(quotes: &[&str]) -> Vec<Response> {
    [REGIONS, PROJECT_TYPES, PURCHASE_TYPES]
        .into_iter()
        .chain(CATALOG_CONFIG)
        .chain(quotes.iter().copied())
        .map(response)
        .collect()
}

#[tokio::test]
async fn project_quote_reads_catalog_by_id_and_posts_the_purchase_spec() {
    use greennode_sdk::storage::CreateProjectInput;
    let server = Server::start(catalog_replies(&[GOLD_QUOTE]));
    let (ctx, _) = RequestContext::new();
    let mut input = CreateProjectInput::new("Gold", 30);
    input.region = "REGION-ID-2".into();
    let quote = client(&server)
        .quote_create_project(&ctx, input)
        .await
        .unwrap();
    assert!(quote.monthly_price > 0.0);
    assert_eq!(quote.monthly_price, quote.total_price);
    let heads = server.heads();
    assert!(heads[7].starts_with(b"POST /billing-api/v2/price?region_id=region-id-2 "));
    let body: serde_json::Value = serde_json::from_slice(&server.bodies()[7]).unwrap();
    assert!(
        body == serde_json::json!({"resourceType":"object_storage","action":"create","resourceInfo":{"quota":30,"purchaseTypeId":4,"projectType":1}})
    );
}

#[tokio::test]
async fn project_types_retains_catalog_metadata_and_quotes_minimum_offers() {
    use greennode_sdk::storage::ListProjectTypesInput;
    let server = Server::start(catalog_replies(&[GOLD_QUOTE, ARCHIVE_QUOTE]));
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .list_project_types(&ctx, ListProjectTypesInput::default())
        .await
        .unwrap();
    let gold = output.items.iter().find(|row| row.name == "Gold").unwrap();
    assert!(!gold.storage_policy.is_empty());
    assert!(
        gold.offers
            .iter()
            .any(|offer| offer.quoted_quota_gb == 30 && offer.monthly_price > 0.0)
    );
    assert_eq!(server.requests(), 9);
}

#[tokio::test]
async fn storage_discovery_quotes_one_filtered_offer_and_tracks_coverage() {
    use greennode_sdk::storage::ListStoragePricesInput;
    let server = Server::start(catalog_replies(&[GOLD_QUOTE]));
    let (ctx, _) = RequestContext::new();
    let result = client(&server)
        .list_storage_prices(
            &ctx,
            ListStoragePricesInput {
                region: "region-id-2".into(),
                type_name: "Gold".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(result.metadata.region, "HCM04");
    assert_eq!(result.metadata.requests, 8);
    assert!(result.metadata.complete);
    assert_eq!(result.items.len(), 1);
    assert_eq!(result.items[0].price_per_gb, Some(1000.0));
}

#[tokio::test]
async fn partial_prices_keep_a_valid_offer_when_a_sibling_offer_conflicts() {
    use greennode_sdk::storage::ListStoragePricesInput;
    let mut types: serde_json::Value = serde_json::from_str(PROJECT_TYPES).unwrap();
    types["datas"][1]["billableResources"][0]["projectTypeId"] = 8.into();
    let types = types.to_string();
    let server = Server::start(
        [REGIONS, &types, PURCHASE_TYPES]
            .into_iter()
            .chain(CATALOG_CONFIG)
            .chain([GOLD_QUOTE])
            .map(response)
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .list_storage_prices(
            &ctx,
            ListStoragePricesInput {
                allow_partial: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::DiscoveryIncomplete);
    let output = failure.partial().unwrap();
    assert_eq!(output.items.len(), 1);
    assert_eq!(output.items[0].price.status, "quoted");
    assert_eq!(output.metadata.failures.len(), 1);
    assert_eq!(server.requests(), 8);
}

#[tokio::test]
async fn partial_storage_prices_quote_the_next_offer_after_item_refusal() {
    use greennode_sdk::storage::ListStoragePricesInput;
    let mut outcomes = Vec::new();
    for (code, class) in [
        (403, ErrorClass::PermissionDenied),
        (404, ErrorClass::NotFound),
    ] {
        let refusal = format!(r#"{{"success":false,"code":{code}}}"#);
        let server = Server::start(catalog_replies(&[&refusal, ARCHIVE_QUOTE]));
        let failure = client(&server)
            .list_storage_prices(
                &RequestContext::new().0,
                ListStoragePricesInput {
                    allow_partial: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), ErrorClass::DiscoveryIncomplete);
        assert!(failure.error().has_identity(class));
        let output = failure.partial().unwrap();
        assert_eq!(output.metadata.failures.len(), 1);
        let quoted = output.items.iter().any(|offer| {
            offer.type_name == "Instant-Archive-2"
                && offer.price.status == "quoted"
                && offer.price.monthly_price == Some(15900.0)
        });
        outcomes.push((code, server.requests(), quoted));
    }
    assert_eq!(outcomes, [(403, 9, true), (404, 9, true)]);
}

#[path = "storage/writes.rs"]
mod writes;

#[path = "storage/auto_renew.rs"]
mod auto_renew;
#[path = "storage/buckets.rs"]
mod buckets;

#[tokio::test]
async fn project_quote_accepts_null_fields_in_unused_purchase() {
    use greennode_sdk::storage::CreateProjectInput;
    let purchases = PURCHASE_TYPES.replace(
        "\"datas\": [",
        "\"datas\": [{\"id\":9,\"name\":\"Other\",\"title\":null,\"status\":0},",
    );
    let mut replies = catalog_replies(&[GOLD_QUOTE]);
    replies[2] = response(&purchases);
    let server = Server::start(replies);
    let (ctx, _) = RequestContext::new();
    let quote = client(&server)
        .quote_create_project(&ctx, CreateProjectInput::new("Gold", 30))
        .await;
    assert!(quote.is_ok());
}

#[tokio::test]
async fn project_quote_reports_baseline_quota_limits() {
    use greennode_sdk::storage::CreateProjectInput;
    for (quota, expected) in [
        (
            29,
            "greennode: invalid input: storage.QuoteCreateProject: QuotaGB must be at least 30 GB",
        ),
        (
            1000000000,
            "greennode: invalid input: storage.QuoteCreateProject: QuotaGB must be at most 2000000 GB",
        ),
    ] {
        let server = Server::start(catalog_replies(&[]));
        let (ctx, _) = RequestContext::new();
        let failure = client(&server)
            .quote_create_project(&ctx, CreateProjectInput::new("Gold", quota))
            .await
            .unwrap_err();
        let api = failure.error().api_error().unwrap();
        assert_eq!(api.message(), expected);
    }
}

#[tokio::test]
async fn catalogue_region_preflight_preserves_operation_errors() {
    use greennode_sdk::storage::{
        CreateProjectInput, ListProjectTypesInput, ListStoragePricesInput,
    };
    let server = Server::start(vec![]);
    let options = ConfigOptions::default()
        .with_region("unsupported".into())
        .with_static_token(Secret::new("toy-storage-token"))
        .with_endpoint_overrides(EndpointOverrides {
            storage: Some(server.origin.clone()),
            ..Default::default()
        });
    let client = Client::new(
        &Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap(),
    );
    let (ctx, _) = RequestContext::new();
    let quote = client
        .quote_create_project(&ctx, CreateProjectInput::new("Gold", 30))
        .await
        .unwrap_err();
    let types = client
        .list_project_types(&ctx, ListProjectTypesInput::default())
        .await
        .unwrap_err();
    let prices = client
        .list_storage_prices(&ctx, ListStoragePricesInput::default())
        .await
        .unwrap_err();
    let projects = client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap_err();
    for (failure, op) in [
        (quote.error(), "storage.QuoteCreateProject"),
        (types.error(), "storage.ListProjectTypes"),
        (prices.error(), "storage.ListStoragePrices"),
    ] {
        assert_eq!(
            failure.api_error().unwrap().message(),
            format!(
                "greennode: invalid input: {op} requires Region a supported config region or an explicit storage region"
            )
        );
    }
    assert_eq!(
        projects.error().api_error().unwrap().message(),
        "greennode: invalid input: storage.ListProjects requires Region an explicit vStorage region when the config region has no default"
    );
    assert_eq!(server.requests(), 0);
}
