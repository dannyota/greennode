use super::*;

pub(super) fn server(responses: Vec<Response>) -> Server {
    Server::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"proj-1","region":"hcm-3"}]}"#,
        )),
    )
}

pub(super) fn client(server: &Server, token: &str) -> Client {
    client_with_options(server, token, ConfigOptions::default())
}

pub(super) fn client_with_options(server: &Server, token: &str, options: ConfigOptions) -> Client {
    use crate::testing::{Product, with_write_loopback};
    let options = options
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_static_token(Secret::new(token))
        .with_endpoint_overrides(EndpointOverrides {
            vlb: Some(format!("{}/regional/", server.origin)),
            ..Default::default()
        });
    let options = with_write_loopback(Product::Vlb, options, server);
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

pub(super) fn assert_parent_requests(server: &Server, write: bool, confirmation: bool) {
    assert_parent_polls(server, write, usize::from(confirmation));
}

pub(super) fn assert_parent_polls(server: &Server, write: bool, polls: usize) {
    let mut expected = vec![
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1 ",
    ];
    if write {
        expected.extend([
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "DELETE /regional/v2/proj-1/loadBalancers/lb-1 ",
        ]);
    }
    expected.extend(std::iter::repeat_n(
        "GET /regional/v2/proj-1/loadBalancers/lb-1 ",
        polls,
    ));
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, expected) in heads.iter().zip(expected) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}

pub(super) fn assert_parent_retry_requests(server: &Server) {
    let expected = [
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "DELETE /regional/v2/proj-1/loadBalancers/lb-1 ",
        "DELETE /regional/v2/proj-1/loadBalancers/lb-1 ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1 ",
    ];
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, expected) in heads.iter().zip(expected) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}

pub(super) fn assert_child_before_write(server: &Server, pool: bool) {
    let mut expected = vec![
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
    ];
    expected.push(if pool {
        "GET /regional/v2/proj-1/loadBalancers/lb-1/pools/pool-1 "
    } else {
        "GET /regional/v2/proj-1/loadBalancers/lb-1/listeners/listener-1 "
    });
    if pool {
        expected.extend([
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "GET /regional/v2/proj-1/loadBalancers/lb-1/listeners ",
        ]);
    }
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, expected) in heads.iter().zip(expected) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}

pub(super) fn assert_pool_retry(server: &Server, count: usize) {
    let expected = [
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1/pools/pool-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1/listeners ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "DELETE /regional/v2/proj-1/loadBalancers/lb-1/pools/pool-1 ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1 ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1/pools/pool-1 ",
    ];
    let heads = server.heads();
    assert_eq!(server.requests(), count);
    assert_eq!(heads.len(), count);
    for (head, expected) in heads.iter().zip(&expected[..count]) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}

pub(super) fn assert_listener_confirmation(server: &Server) {
    let expected = [
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1/listeners/listener-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "DELETE /regional/v2/proj-1/loadBalancers/lb-1/listeners/listener-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /regional/v2/proj-1/loadBalancers/lb-1/listeners ",
    ];
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, path) in heads.iter().zip(expected) {
        assert!(head.starts_with(path.as_bytes()));
    }
}
