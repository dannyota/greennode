use super::*;

mod identity;

#[tokio::test]
async fn vpc_delete_reports_observed_preflight_absence() {
    let server = locked_server(vec![reply(
        "404 Not Found",
        r#"{"message":"The VPC vpc-1 was not found in the requested project inventory"}"#,
    )]);
    let failure = client(&server)
        .delete_vpc(
            &RequestContext::new().0,
            DeleteVpcInput {
                vpc_id: "vpc-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_locked_requests(&server, "vpc", false, false);
}

#[tokio::test]
async fn vpc_delete_rejects_unproven_preflight_404() {
    let server = locked_server(vec![reply("404 Not Found", "{}")]);
    let failure = client(&server)
        .delete_vpc(
            &RequestContext::new().0,
            DeleteVpcInput {
                vpc_id: "vpc-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_locked_requests(&server, "vpc", false, false);
}

#[tokio::test]
async fn route_table_delete_rejects_unproven_preflight_404() {
    let server = locked_server(vec![reply("404 Not Found", "{}")]);
    let failure = client(&server)
        .delete_route_table(
            &RequestContext::new().0,
            DeleteRouteTableInput::new("table-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_locked_requests(&server, "table", false, false);
}

#[tokio::test]
async fn route_table_delete_withholds_unclassified_provider_refusal() {
    let server = locked_server(vec![
        reply(
            "200 OK",
            r#"{"data":{"uuid":"table-1","status":"ACTIVE","networkId":"vpc-1","routes":[]}}"#,
        ),
        reply("200 OK", r#"{"id":"vpc-1"}"#),
        reply("200 OK", "[]"),
        reply(
            "400 Bad Request",
            r#"{"code":"provider-code","message":"synthetic-provider-marker"}"#,
        ),
    ]);
    let failure = client(&server)
        .delete_route_table(
            &RequestContext::new().0,
            DeleteRouteTableInput::new("table-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().api_error().unwrap().code(), "BadRequest");
    assert!(
        !failure
            .error()
            .api_error()
            .unwrap()
            .message()
            .contains("synthetic-provider-marker")
    );
    assert_locked_requests(&server, "table", true, false);
}

#[tokio::test]
async fn vpc_delete_rejects_unproven_confirmation_404() {
    let server = locked_server(vec![
        reply("200 OK", r#"{"id":"vpc-1"}"#),
        reply("200 OK", "[]"),
        reply("200 OK", ""),
        reply("404 Not Found", "{}"),
    ]);
    let failure = client(&server)
        .delete_vpc(
            &RequestContext::new().0,
            DeleteVpcInput {
                vpc_id: "vpc-1".into(),
                no_wait: false,
            },
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_locked_requests(&server, "vpc", true, true);
}

#[tokio::test]
async fn vpc_delete_accepts_observed_confirmation_absence() {
    let server = locked_server(vec![
        reply("200 OK", r#"{"id":"vpc-1"}"#),
        reply("200 OK", "[]"),
        reply("200 OK", ""),
        reply(
            "404 Not Found",
            r#"{"message":"The VPC vpc-1 was not found in the requested project inventory"}"#,
        ),
    ]);
    client(&server)
        .delete_vpc(
            &RequestContext::new().0,
            DeleteVpcInput {
                vpc_id: "vpc-1".into(),
                no_wait: false,
            },
        )
        .await
        .unwrap();
    assert_locked_requests(&server, "vpc", true, true);
}

#[tokio::test]
async fn vpc_delete_rejects_unproven_delete_404() {
    let server = locked_server(vec![
        reply("200 OK", r#"{"id":"vpc-1"}"#),
        reply("200 OK", "[]"),
        reply("404 Not Found", "{}"),
    ]);
    let failure = client(&server)
        .delete_vpc(
            &RequestContext::new().0,
            DeleteVpcInput {
                vpc_id: "vpc-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_locked_requests(&server, "vpc", true, false);
}

#[tokio::test]
async fn vpc_delete_refuses_redirect_without_following() {
    let server = locked_server(vec![
        reply("200 OK", r#"{"id":"vpc-1"}"#),
        reply("200 OK", "[]"),
        Response::Http {
            status: "302 Found".into(),
            headers: vec![
                ("Location".into(), "/other".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
    ]);
    let failure = client(&server)
        .delete_vpc(
            &RequestContext::new().0,
            DeleteVpcInput {
                vpc_id: "vpc-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.error().api_error().unwrap().status(), Some(302));
    assert_locked_requests(&server, "vpc", true, false);
}

#[tokio::test]
async fn vpc_refusal_decodes_go_surrogate_replacement() {
    let server = locked_server(vec![
        reply("200 OK", r#"{"id":"vpc-1"}"#),
        reply("200 OK", "[]"),
        reply(
            "400 Bad Request",
            r#"{"message":"contains the subnet \uD800"}"#,
        ),
    ]);
    let failure = client(&server)
        .delete_vpc(&RequestContext::new().0, DeleteVpcInput::new("vpc-1"))
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .detail::<crate::network::ResourceInUse>()
            .is_some()
    );
    assert_locked_requests(&server, "vpc", true, false);
}

#[tokio::test]
async fn vpc_delete_withholds_provider_subnet_refusal_text() {
    let marker = "synthetic provider contains the subnet details";
    let server = locked_server(vec![
        reply("200 OK", r#"{"id":"vpc-1"}"#),
        reply("200 OK", "[]"),
        reply(
            "400 Bad Request",
            r#"{"message":"synthetic provider contains the subnet details"}"#,
        ),
    ]);
    let failure = client(&server)
        .delete_vpc(
            &RequestContext::new().0,
            DeleteVpcInput {
                vpc_id: "vpc-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .detail::<crate::network::ResourceInUse>()
            .is_some()
    );
    assert_eq!(failure.error().api_error().unwrap().status(), Some(400));
    assert!(!failure.error().to_string().contains(marker));
    assert!(
        !failure
            .error()
            .api_error()
            .unwrap()
            .message()
            .contains(marker)
    );
    assert_locked_requests(&server, "vpc", true, false);
}

#[tokio::test]
async fn opaque_network_deletes_accept_plain_text() {
    let vpc = locked_server(vec![
        reply("200 OK", r#"{"id":"vpc-1"}"#),
        reply("200 OK", "[]"),
        reply("200 OK", "accepted"),
    ]);
    assert!(
        client(&vpc)
            .delete_vpc(
                &RequestContext::new().0,
                DeleteVpcInput {
                    vpc_id: "vpc-1".into(),
                    no_wait: true
                }
            )
            .await
            .is_ok()
    );
    assert_locked_requests(&vpc, "vpc", true, false);
}

#[tokio::test]
async fn opaque_route_table_delete_accepts_plain_text() {
    let table = locked_server(vec![
        reply(
            "200 OK",
            r#"{"data":{"uuid":"table-1","status":"ACTIVE","networkId":"vpc-1","routes":[]}}"#,
        ),
        reply("200 OK", r#"{"id":"vpc-1"}"#),
        reply("200 OK", "[]"),
        reply("202 Accepted", "accepted"),
    ]);
    assert!(
        client(&table)
            .delete_route_table(
                &RequestContext::new().0,
                DeleteRouteTableInput {
                    route_table_id: "table-1".into(),
                    no_wait: true
                }
            )
            .await
            .is_ok()
    );
    assert_locked_requests(&table, "table", true, false);
}

pub(super) fn locked_server(responses: Vec<Response>) -> Server {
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

pub(super) fn client(server: &Server) -> crate::network::Client {
    use crate::testing::{Product, with_write_loopback};
    let options = crate::ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_static_token(crate::Secret::new("toy-credential"));
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    crate::network::Client::new(&crate::Config::new(options).unwrap())
}

pub(super) fn assert_locked_requests(server: &Server, kind: &str, write: bool, confirmation: bool) {
    let target = if kind == "vpc" {
        "/v2/proj-1/networks/vpc-1"
    } else {
        "/v2/proj-1/route-table/table-1"
    };
    let mut expected = vec![
        ("GET", "/accounts-api/v1/auth/userinfo"),
        ("GET", "/v1/projects"),
        ("GET", "/accounts-api/v1/auth/userinfo"),
        ("GET", "/v1/projects"),
        ("GET", target),
    ];
    if write {
        if kind == "table" {
            expected.push(("GET", "/v2/proj-1/networks/vpc-1"));
        }
        expected.push(("GET", "/v2/proj-1/networks/vpc-1/subnets"));
        expected.extend([
            ("GET", "/accounts-api/v1/auth/userinfo"),
            ("GET", "/v1/projects"),
            ("DELETE", target),
        ]);
    }
    if confirmation {
        expected.push(("GET", target));
    }
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, (method, path)) in heads.iter().zip(expected) {
        let line = std::str::from_utf8(head).unwrap().lines().next().unwrap();
        let mut parts = line.split_whitespace();
        assert_eq!(parts.next(), Some(method));
        assert_eq!(parts.next().unwrap().split('?').next(), Some(path));
    }
}
