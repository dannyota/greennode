mod case_tests;

use super::*;
use crate::wire::test_server::{Response, Server};
use crate::{ConfigOptions, EndpointOverrides, Secret};

fn response(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn client(server: &Server) -> Client {
    client_with(
        server,
        ConfigOptions::default().with_static_token(Secret::new("synthetic-registry-token")),
    )
}

fn client_with(server: &Server, options: ConfigOptions) -> Client {
    let config = Config::new(options.with_region("hcm-3".into()).with_endpoint_overrides(
        EndpointOverrides {
            container_registry: Some(server.origin.clone()),
            ..Default::default()
        },
    ))
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    Client::new(&config)
}

#[tokio::test]
async fn delete_repository_requires_explicit_zero_image_count() {
    let server = Server::start(vec![response("200 OK", r#"{"uuid":"repo-1"}"#)]);
    let error = client(&server)
        .delete_repository(
            &RequestContext::new().0,
            DeleteRepositoryInput::new("repo-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn create_user_preserves_only_the_secret_after_reflected_candidate() {
    let server = Server::start(vec![
        response("200 OK", r#"[{"uuid":"policy-1","action":"pull"}]"#),
        response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
        response("200 OK", r#"{"secretKey":"issued-secret-canary"}"#),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"robot-1","name":"app-ci","description":"issued-secret-canary"}],"totalPage":1,"totalItem":1}"#,
        ),
    ]);
    let error = client(&server)
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["pull".into()])],
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(
        error.error().detail::<ErrorDetail>(),
        Some(&ErrorDetail::UserNotFound)
    );
    let partial = error.partial().unwrap();
    assert!(partial.user.id.is_empty());
    assert!(partial.secret_key().expose_secret() == "issued-secret-canary");
    assert!(
        !serde_json::to_string(partial)
            .unwrap()
            .contains("issued-secret-canary")
    );
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn repository_confirmation_failure_keeps_clean_partial_and_refuses_reflected_acknowledgement()
{
    let server = Server::start(vec![
        response(
            "202 Accepted",
            r#"{"uuid":"repo-1","name":"app-images","quotaUsed":0.5}"#,
        ),
        response("403 Forbidden", "{}"),
    ]);
    let error = client(&server)
        .create_repository(
            &RequestContext::new().0,
            CreateRepositoryInput::new("app-images", 4),
        )
        .await
        .unwrap_err();
    assert!(error.error().has_class(ErrorClass::NotSettled));
    assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    let partial = error.partial().unwrap();
    assert_eq!(partial.repository.id, "repo-1");
    assert_eq!(partial.repository.name, "app-images");
    assert!(
        server.bodies()[0] == br#"{"isPublic":false,"quotaLimit":4,"repoName":"app-images"}"#,
        "repository request keys are out of order"
    );
    let body: serde_json::Value = serde_json::from_slice(&server.bodies()[0]).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"repoName":"app-images","quotaLimit":4,"isPublic":false})
    );
    assert_eq!(server.requests(), 2);
    let server = Server::start(vec![response(
        "202 Accepted",
        r#"{"uuid":"repo-1","name":"synthetic-registry-token"}"#,
    )]);
    let failure = client(&server)
        .create_repository(
            &RequestContext::new().0,
            CreateRepositoryInput::new("app-images", 4),
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn delete_user_confirms_absence_without_replaying_delete() {
    let server = Server::start(vec![
        response("500 Internal Server Error", "{}"),
        response("200 OK", r#"{"listData":[],"totalPage":0,"totalItem":0}"#),
    ]);
    let error = client(&server)
        .delete_user(&RequestContext::new().0, DeleteUserInput::new("robot-1"))
        .await
        .unwrap_err();
    assert!(error.error().has_class(ErrorClass::NotFound));
    assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(error.partial().is_none());
    let heads = server.heads();
    assert!(heads[0].starts_with(b"DELETE /v1/user/robot-1 "));
    assert!(heads[1].starts_with(b"GET /v1/user?name=&size=10000 "));
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn mutation_503_is_never_replayed() {
    let ctx = RequestContext::new().0;
    let server = Server::start(vec![response("503 Service Unavailable", "{}")]);
    let error = client(&server)
        .create_repository(&ctx, CreateRepositoryInput::new("app-images", 4))
        .await
        .unwrap_err();
    assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(error.partial().is_none());
    assert_eq!(server.requests(), 1);

    let server = Server::start(vec![
        response("200 OK", r#"{"uuid":"repo-1","imageCount":0}"#),
        response("503 Service Unavailable", "{}"),
    ]);
    let error = client(&server)
        .delete_repository(&ctx, DeleteRepositoryInput::new("repo-1"))
        .await
        .unwrap_err();
    assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(error.partial().is_none());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn create_user_validates_later_pages_before_post() {
    let server = Server::start(vec![
        response("200 OK", r#"[{"uuid":"policy-1","action":"pull"}]"#),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"robot-1","name":"somebody"}],"page":1,"totalPage":2,"totalItem":2}"#,
        ),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"robot-2","name":"app-ci"}],"page":2,"totalPage":2,"totalItem":2}"#,
        ),
    ]);
    let error = client(&server)
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["pull".into()])],
            ),
        )
        .await
        .unwrap_err();
    assert!(error.error().has_class(ErrorClass::InvalidInput));
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 3);
    assert!(server.heads()[2].starts_with(b"GET /v1/user?name=app-ci&page=2&size=10000 "));
}

#[derive(Default)]
struct SequenceProvider {
    calls: std::sync::atomic::AtomicUsize,
    fail_at: Option<usize>,
    write_bearer: Option<&'static str>,
}

impl crate::CredentialsProvider for SequenceProvider {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<crate::Token, Error>> + Send + 'a>>
    {
        Box::pin(async move {
            let count = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if self.fail_at == Some(count) {
                return Err(Error::provider_failed());
            }
            let token = match (count, self.write_bearer) {
                (2, Some(token)) => Secret::new(token),
                _ => Secret::new(format!("synthetic-bearer-{count}")),
            };
            Ok(crate::Token::new(token, None))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn repository_delete_rechecks_the_zero_image_read_with_the_write_bearer() {
    for (note, reflects) in [("ordinary-note", false), ("synthetic-bearer-1", true)] {
        let body = serde_json::json!({"uuid":"repo-1","imageCount":0,"note":note}).to_string();
        let server = Server::start(vec![
            response("200 OK", &body),
            response("202 Accepted", ""),
        ]);
        let client = client_with(
            &server,
            ConfigOptions::default()
                .with_credentials_provider(Arc::new(SequenceProvider::default())),
        );
        let result = client
            .delete_repository(
                &RequestContext::new().0,
                DeleteRepositoryInput {
                    no_wait: true,
                    ..DeleteRepositoryInput::new("repo-1")
                },
            )
            .await;
        assert_eq!(
            result.map(|_| ()).map_err(|error| error.write_dispatch()),
            if reflects {
                Err(WriteDispatch::NotSent)
            } else {
                Ok(())
            }
        );
        assert_eq!(server.requests(), if reflects { 1 } else { 2 });
    }
}

#[tokio::test]
async fn user_preflight_rejects_reflection_of_bearer_from_permission_read() {
    let server = Server::start(vec![
        response("200 OK", r#"[{"uuid":"policy-1","action":"pull"}]"#),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"robot-1","name":"other-user","backendName":"synthetic-bearer-0"}],"totalPage":1,"totalItem":1}"#,
        ),
    ]);
    let client = client_with(
        &server,
        ConfigOptions::default().with_credentials_provider(Arc::new(SequenceProvider::default())),
    );
    let error = client
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["pull".into()])],
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 2);
    assert!(
        server.heads()[1]
            .windows(b"synthetic-bearer-1".len())
            .any(|value| value == b"synthetic-bearer-1")
    );
}

#[tokio::test]
async fn create_user_rechecks_policy_and_repository_ids_against_write_bearer() {
    let header_id = format!(
        "pre{}post",
        data_encoding::BASE64URL_NOPAD.encode(b"Bearer jkl")
    );
    for (policy, repository) in [
        ("pre6A6B6Cpost", "repo-1"),
        ("policy-1", "pre6A6B6Cpost"),
        (header_id.as_str(), "repo-1"),
        ("policy-1", header_id.as_str()),
    ] {
        let server = Server::start(vec![
            response(
                "200 OK",
                &format!(r#"[{{"uuid":"{policy}","action":"pull"}}]"#),
            ),
            response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
            response("200 OK", "{}"),
        ]);
        let provider = Arc::new(SequenceProvider {
            write_bearer: Some("jkl"),
            ..SequenceProvider::default()
        });
        let client = client_with(
            &server,
            ConfigOptions::default().with_credentials_provider(provider.clone()),
        );
        let failure = client
            .create_user(
                &RequestContext::new().0,
                CreateUserInput::new(
                    "app-ci",
                    vec![UserPermission::new(repository, vec!["pull".into()])],
                ),
            )
            .await
            .unwrap_err();
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::Relaxed), 3);
        assert_eq!(server.requests(), 2);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert!(failure.error().has_identity(ErrorClass::InvalidInput));
    }
}

#[tokio::test]
async fn create_user_keeps_authentication_error_from_name_preflight() {
    let server = Server::start(vec![response(
        "200 OK",
        r#"[{"uuid":"policy-1","action":"pull"}]"#,
    )]);
    let provider = SequenceProvider {
        fail_at: Some(1),
        ..SequenceProvider::default()
    };
    let client = client_with(
        &server,
        ConfigOptions::default().with_credentials_provider(Arc::new(provider)),
    );
    let failure = client
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["pull".into()])],
            ),
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::Auth));
    assert!(failure.error().api_error().is_none());
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn sensitive_preflight_distinguishes_invalid_json_and_shape() {
    for (body, message) in [
        ("[", "invalid JSON response; body withheld"),
        ("{}", "response failed to decode; body withheld"),
    ] {
        let server = Server::start(vec![response("200 OK", body)]);
        let failure = client(&server)
            .create_user(
                &RequestContext::new().0,
                CreateUserInput::new(
                    "app-ci",
                    vec![UserPermission::new("repo-1", vec!["pull".into()])],
                ),
            )
            .await
            .unwrap_err();
        let api = failure.error().api_error().unwrap();
        assert_eq!(api.message(), message);
        assert_eq!(api.operation(), "containerregistry.CreateUser");
        assert_eq!(api.status(), None);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn unsafe_permission_response_is_refused_before_action_lookup() {
    let server = Server::start(vec![response(
        "200 OK",
        r#"[{"uuid":"policy-1","action":"synthetic-registry-\u0007token"}]"#,
    )]);
    let failure = client(&server)
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["unknown".into()])],
            ),
        )
        .await
        .unwrap_err();
    let message = failure.error().api_error().unwrap().message();
    assert!(!message.contains("synthetic-registry-token"));
    assert!(message.contains("unsafe registry response"));
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn failed_lookup_keeps_private_delivery_outside_the_error() {
    let server = Server::start(vec![
        response("200 OK", r#"[{"uuid":"policy-1","action":"pull"}]"#),
        response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
        response("200 OK", r#"{"secretKey":"issued-secret-canary"}"#),
    ]);
    let provider = SequenceProvider {
        fail_at: Some(3),
        ..SequenceProvider::default()
    };
    let client = client_with(
        &server,
        ConfigOptions::default().with_credentials_provider(Arc::new(provider)),
    );
    let failure = client
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["pull".into()])],
            ),
        )
        .await
        .unwrap_err();
    assert!(failure.partial().is_none());
    assert!(
        issued_user_secret(&failure)
            .is_some_and(|key| key.expose_secret() == "issued-secret-canary")
    );
    let (error, partial, dispatch) = failure.into_parts();
    assert_eq!(
        error.detail::<ErrorDetail>(),
        Some(&ErrorDetail::UserNotFound)
    );
    assert_eq!(dispatch, WriteDispatch::MayHaveBeenSent);
    assert!(issued_user_secret(&Failure::new(error, partial, dispatch)).is_none());
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn reflected_registry_404_does_not_confirm_deletion() {
    for (receipt, allowed) in [
        (response("404 Not Found", "{}"), true),
        (response("404 Not Found", "repository is missing"), true),
        (
            response("404 Not Found", r#"{"note":"synthetic-registry-token"}"#),
            false,
        ),
        (
            response("404 Not Found", "reflected synthetic-registry-token"),
            false,
        ),
        (Server::oversized("404 Not Found"), false),
    ] {
        let server = Server::start(vec![
            response("200 OK", r#"{"uuid":"repo-1","imageCount":0}"#),
            response("202 Accepted", ""),
            receipt,
        ]);
        let result = client(&server)
            .delete_repository(
                &RequestContext::new().0,
                DeleteRepositoryInput::new("repo-1"),
            )
            .await;
        assert_eq!(result.is_ok(), allowed);
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn delete_repository_accepts_only_complete_clean_inventory_after_500() {
    for (inventory, confirmed) in [
        (r#"{"data":[],"totalPage":0,"totalItem":0}"#, true),
        (
            r#"{"data":[],"totalPage":0,"totalItem":0,"note":"synthetic-registry-token"}"#,
            false,
        ),
        (r#"{"data":[],"totalPage":2,"totalItem":3}"#, false),
    ] {
        let server = Server::start(vec![
            response("200 OK", r#"{"uuid":"repo-1","imageCount":0}"#),
            response("202 Accepted", ""),
            response("500 Internal Server Error", "{}"),
            response("200 OK", inventory),
        ]);
        let result = client(&server)
            .delete_repository(
                &RequestContext::new().0,
                DeleteRepositoryInput::new("repo-1"),
            )
            .await;
        assert_eq!(result.is_ok(), confirmed);
        if let Err(failure) = result {
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        }
        assert_eq!(server.requests(), 4);
    }
}

#[tokio::test]
async fn redirected_registry_inventory_cannot_confirm_absence() {
    for (route, user) in [
        ("/v1/user?name=someone", true),
        ("/v1/repository?name=other", false),
    ] {
        let server = Server::start(vec![
            response("500 Internal Server Error", "{}"),
            Response::Http {
                status: "307 Temporary Redirect".into(),
                headers: vec![
                    ("Location".into(), route.into()),
                    ("Content-Length".into(), "0".into()),
                ],
                body: Vec::new(),
            },
            response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
        ]);
        let ctx = RequestContext::new().0;
        let client = client(&server);
        let (error, dispatch) = if user {
            let failure = client
                .delete_user(&ctx, DeleteUserInput::new("user-1"))
                .await
                .unwrap_err();
            (failure.error().class(), failure.write_dispatch())
        } else {
            let failure = client
                .get_repository(&ctx, GetRepositoryInput::new("repo-1"))
                .await
                .unwrap_err();
            (failure.error().class(), failure.write_dispatch())
        };
        assert_ne!(error, ErrorClass::NotFound);
        assert_eq!(
            dispatch,
            if user {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotAWrite
            }
        );
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn repository_create_rechecks_issued_id_receipt_before_confirmation() {
    let server = Server::start(vec![
        response(
            "202 Accepted",
            r#"{"uuid":"repo-1","unknown":"synthetic-bearer-1"}"#,
        ),
        response("200 OK", r#"{"uuid":"repo-1","name":"ordinary"}"#),
    ]);
    let client = client_with(
        &server,
        ConfigOptions::default()
            .with_credentials_provider(std::sync::Arc::new(SequenceProvider::default())),
    );
    let failure = client
        .create_repository(
            &RequestContext::new().0,
            CreateRepositoryInput::new("ordinary", 1),
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn registry_private_delivery_only_extracts_the_declared_secret() {
    let server = Server::start(vec![
        response("200 OK", r#"[{"uuid":"policy-1","action":"pull"}]"#),
        response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
        response(
            "200 OK",
            r#"{"secretKey":"clientSecret-is-valid","unknown":"synthetic-registry-token"}"#,
        ),
    ]);
    let failure = client(&server)
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["pull".into()])],
            ),
        )
        .await
        .unwrap_err();
    assert!(
        issued_user_secret(&failure).is_some_and(|s| s.expose_secret() == "clientSecret-is-valid")
    );
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn oversized_issued_registry_key_invalidates_private_delivery_and_lookup() {
    let value = "!".repeat(131_073);
    let issued = serde_json::json!({"secretKey": value, "echo": value}).to_string();
    let server = Server::start(vec![
        response("200 OK", r#"[{"uuid":"policy-1","action":"pull"}]"#),
        response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
        response("200 OK", &issued),
    ]);
    let failure = client(&server)
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["pull".into()])],
            ),
        )
        .await
        .unwrap_err();
    assert!(issued_user_secret(&failure).is_none());
    assert!(failure.partial().is_none());
    assert_eq!(failure.error().class(), crate::ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn discarded_registry_write_acknowledgement_checks_transport_credentials() {
    let server = Server::start(vec![response(
        "200 OK",
        r#"{"ignored":"synthetic-registry-token"}"#,
    )]);
    let failure = client(&server)
        .delete_user(&RequestContext::new().0, DeleteUserInput::new("user-1"))
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn registry_delete_classifies_undeclared_success_status_without_discard_screen() {
    let server = Server::start(vec![response(
        "201 Created",
        r#"{"ignored":"synthetic-registry-token"}"#,
    )]);
    let failure = client(&server)
        .delete_user(&RequestContext::new().0, DeleteUserInput::new("user-1"))
        .await
        .unwrap_err();
    assert_eq!(
        failure
            .error()
            .api_error()
            .and_then(crate::ApiError::status),
        Some(201)
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(!failure.error().has_identity(ErrorClass::NotSettled));
}
