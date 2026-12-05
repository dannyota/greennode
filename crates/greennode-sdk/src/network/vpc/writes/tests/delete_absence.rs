use super::*;

#[tokio::test]
async fn vpc_delete_reports_observed_preflight_absence() {
    let server = Server::start(vec![reply(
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
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn vpc_delete_rejects_unproven_preflight_404() {
    let server = Server::start(vec![reply("404 Not Found", "{}")]);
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
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn route_table_delete_rejects_unproven_preflight_404() {
    let server = Server::start(vec![reply("404 Not Found", "{}")]);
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
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn route_table_delete_withholds_unclassified_provider_refusal() {
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn vpc_delete_rejects_unproven_confirmation_404() {
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn vpc_delete_accepts_observed_confirmation_absence() {
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn vpc_delete_rejects_unproven_delete_404() {
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn vpc_delete_refuses_redirect_without_following() {
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn vpc_refusal_decodes_go_surrogate_replacement() {
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn vpc_delete_withholds_provider_subnet_refusal_text() {
    let marker = "synthetic provider contains the subnet details";
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn opaque_network_deletes_accept_plain_text() {
    let vpc = Server::start(vec![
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
}

#[tokio::test]
async fn opaque_route_table_delete_accepts_plain_text() {
    let table = Server::start(vec![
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
}
