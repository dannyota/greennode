use super::*;
use crate::testing::{Product, with_write_loopback};
use crate::{Config, ConfigOptions, WriteDispatch};

const CALLER: &str = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
const ONE: &str = r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#;
const TWO: &str = r#"{"projects":[{"projectId":"project-1","region":"hcm-3"},{"projectId":"project-2","region":"hcm-3"}]}"#;

fn reply(body: &str) -> Response {
    Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn config(server: &Server, configured: bool) -> Config {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-token"));
    let options = if configured {
        options.with_project_id("project-1".into())
    } else {
        options
    };
    let options = with_write_loopback(Product::Vlb, options, server);
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Config::new(options).unwrap()
}

fn assert_paths(server: &Server, paths: &[&str]) {
    let heads = server.heads();
    assert_eq!(server.requests(), paths.len());
    assert_eq!(heads.len(), paths.len());
    for (head, path) in heads.iter().zip(paths) {
        assert!(head.starts_with(path.as_bytes()));
    }
}

async fn delete(
    config: &Config,
) -> Result<
    crate::loadbalancer::DeleteLoadBalancerOutput,
    Box<crate::Failure<crate::loadbalancer::DeleteLoadBalancerOutput>>,
> {
    crate::loadbalancer::Client::new(config)
        .delete_load_balancer(
            &RequestContext::new().0,
            crate::loadbalancer::DeleteLoadBalancerInput {
                load_balancer_id: "lb-1".into(),
                no_wait: true,
            },
        )
        .await
        .map_err(Box::new)
}

#[tokio::test]
async fn bootstrap_rejects_ambiguous_inventory_after_cached_discovery() {
    let server = Server::start(vec![reply(ONE), reply(CALLER), reply(TWO)]);
    let config = config(&server, false);
    let ctx = RequestContext::new().0;
    assert_eq!(
        config.session().require_project_id(&ctx).await.unwrap(),
        "project-1"
    );
    let failure = delete(&config).await.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_paths(
        &server,
        &[
            "GET /v1/projects ",
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
        ],
    );
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn bootstrap_replaces_cached_unconfigured_project_and_proof() {
    let replacement = r#"{"projects":[{"projectId":"project-2","region":"hcm-3"}]}"#;
    let server = Server::start(vec![
        reply(ONE),
        reply(CALLER),
        reply(replacement),
        reply(CALLER),
        reply(replacement),
        reply(r#"{"data":{"uuid":"lb-1","progressStatus":"CREATED"}}"#),
        reply(CALLER),
        reply(replacement),
        Response::Http {
            status: "202 Accepted".into(),
            headers: vec![("Content-Length".into(), "0".into())],
            body: Vec::new(),
        },
    ]);
    let config = config(&server, false);
    let ctx = RequestContext::new().0;
    assert_eq!(
        config.session().require_project_id(&ctx).await.unwrap(),
        "project-1"
    );
    assert!(delete(&config).await.is_ok());
    assert_eq!(
        config.session().require_project_id(&ctx).await.unwrap(),
        "project-2"
    );
    assert_paths(
        &server,
        &[
            "GET /v1/projects ",
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "GET /v2/project-2/loadBalancers/lb-1 ",
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "DELETE /v2/project-2/loadBalancers/lb-1 ",
        ],
    );
}

#[tokio::test]
async fn bound_project_probe_selects_bound_project_from_multiple_rows() {
    let server = Server::start(vec![
        reply(CALLER),
        reply(ONE),
        reply(CALLER),
        reply(TWO),
        reply(r#"{"data":{"uuid":"lb-1","progressStatus":"CREATED"}}"#),
        reply(CALLER),
        reply(TWO),
        Response::Http {
            status: "202 Accepted".into(),
            headers: vec![("Content-Length".into(), "0".into())],
            body: Vec::new(),
        },
    ]);
    assert!(delete(&config(&server, false)).await.is_ok());
    assert_paths(
        &server,
        &[
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "GET /v2/project-1/loadBalancers/lb-1 ",
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "DELETE /v2/project-1/loadBalancers/lb-1 ",
        ],
    );
}

#[tokio::test]
async fn locked_project_probe_rejects_whitespace_ids_in_unrelated_rows() {
    for whitespace in [" ", "\u{0085}", "\u{2003}"] {
        for later_route in [false, true] {
            let bad = serde_json::json!({"projects":[{"projectId":"project-1","region":"hcm-3"},{"projectId":whitespace,"region":"other"}]}).to_string();
            let mut replies = vec![reply(CALLER)];
            if later_route {
                replies.extend([reply(ONE), reply(CALLER)]);
            }
            replies.push(reply(&bad));
            let server = Server::start(replies);
            let failure = delete(&config(&server, true)).await.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            let paths: &[&str] = if later_route {
                &[
                    "GET /accounts-api/v1/auth/userinfo ",
                    "GET /v1/projects ",
                    "GET /accounts-api/v1/auth/userinfo ",
                    "GET /v1/projects ",
                ]
            } else {
                &["GET /accounts-api/v1/auth/userinfo ", "GET /v1/projects "]
            };
            assert_paths(&server, paths);
            assert_eq!(
                failure.error().api_error().unwrap().code(),
                "InvalidResponse"
            );
        }
    }
}

#[tokio::test]
async fn caller_probe_rejects_whitespace_user_ids() {
    for whitespace in [" ", "\u{0085}", "\u{2003}"] {
        let body = serde_json::json!({"userId":whitespace,"accountId":1,"userType":"iam-user"})
            .to_string();
        let server = Server::start(vec![reply(&body)]);
        let failure = delete(&config(&server, true)).await.unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "InvalidResponse"
        );
        assert_paths(&server, &["GET /accounts-api/v1/auth/userinfo "]);
    }
}
