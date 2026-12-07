use super::*;

#[tokio::test]
async fn route_tables_accept_a_discovered_project_with_underscore() {
    let server = Server::start(vec![
        response("200 OK", r#"{"projects":[{"projectId":"project_1"}]}"#),
        response(
            "200 OK",
            r#"{"listData":[],"page":1,"pageSize":10,"totalPage":0,"totalItem":0}"#,
        ),
    ]);
    let config = Config::new(with_product_loopback(Product::Vserver, options(), &server)).unwrap();
    let output = Client::new(&config)
        .list_route_tables(&RequestContext::new().0, ListRouteTablesInput::default())
        .await
        .unwrap();
    assert!(output.items.is_empty());
    assert_eq!(server.requests(), 2);
    assert!(server.heads()[1].starts_with(b"GET /v2/project_1/route-table?"));
}

#[tokio::test]
async fn direct_vpc_and_endpoint_404s_keep_the_bound_proof() {
    let ctx = RequestContext::new().0;
    let server = Server::start(vec![response(
        "404 Not Found",
        r#"{"code":"VPCMissing","message":"provider \ud800 missing"}"#,
    )]);
    let config = Config::new(with_product_loopback(
        Product::Vserver,
        options().with_project_id("proj-1".into()),
        &server,
    ))
    .unwrap();
    let failure = Client::new(&config)
        .get_vpc(&ctx, GetVpcInput::new("vpc-1"))
        .await
        .unwrap_err();
    assert!(crate::confirms_absence(
        failure.error(),
        "network.GetVPC",
        "GET",
        "v2/{}/networks/{}"
    ));
    assert_eq!(failure.error().api_error().unwrap().code(), "VPCMissing");
    let server = Server::start(vec![
        response(
            "200 OK",
            r#"{"success":true,"data":[{"uuid":"zone-1","gatewayUrl":"https://hcm-3-vnetwork.console.greennode.ai/vnetwork-gateway/"}]}"#,
        ),
        response("404 Not Found", "{}"),
    ]);
    let config = Config::new(with_product_loopback(
        Product::Vnetwork,
        options().with_project_id("proj-1".into()),
        &server,
    ))
    .unwrap();
    let failure = Client::new(&config)
        .get_endpoint(&ctx, GetEndpointInput::new("endpoint-1"))
        .await
        .unwrap_err();
    assert!(crate::confirms_absence(
        failure.error(),
        "network.GetEndpoint",
        "GET",
        "vnetwork/v1/{}/{}/endpoints/{}"
    ));
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn protected_network_reads_keep_the_classified_404_proof() {
    let server = Server::start((0..3).map(|_| response("404 Not Found", "{}")).collect());
    let config = Config::new(with_product_loopback(
        Product::Vserver,
        options().with_project_id("proj-1".into()),
        &server,
    ))
    .unwrap();
    let client = Client::new(&config);
    let ctx = RequestContext::new().0;
    let group = client
        .get_security_group(&ctx, GetSecurityGroupInput::new("group-1"))
        .await
        .unwrap_err();
    assert!(crate::confirms_absence(
        group.error(),
        "network.GetSecurityGroup",
        "GET",
        "v2/{}/secgroups/{}"
    ));
    let acl = client
        .get_network_acl(&ctx, GetNetworkAclInput::new("acl-1"))
        .await
        .unwrap_err();
    assert!(crate::confirms_absence(
        acl.error(),
        "network.GetNetworkACL",
        "GET",
        "v2/{}/network-acl/{}"
    ));
    let route = client
        .get_route_table(&ctx, GetRouteTableInput::new("route-1"))
        .await
        .unwrap_err();
    assert!(crate::confirms_absence(
        route.error(),
        "network.GetRouteTable",
        "GET",
        "v2/{}/route-table/{}"
    ));
    assert_eq!(server.requests(), 3);
    let server = Server::start(vec![response("404 Not Found", "{}")]);
    let config = Config::new(with_product_loopback(
        Product::Vnetwork,
        options().with_project_id("proj-1".into()),
        &server,
    ))
    .unwrap();
    let vpn = Client::new(&config)
        .list_vpn_connections(&ctx, ListVpnConnectionsInput::default())
        .await
        .unwrap_err();
    assert!(crate::confirms_absence(
        vpn.error(),
        "network.ListVPNConnections",
        "GET",
        "vnetwork/v1/{}/vpns"
    ));
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn protected_network_rebuild_preserves_class_when_the_status_is_hidden() {
    let server = Server::start(vec![response("404 Not Found", "{}")]);
    let config = Config::new(with_product_loopback(
        Product::Vserver,
        options()
            .with_static_token(Secret::new("404"))
            .with_project_id("proj-1".into()),
        &server,
    ))
    .unwrap();
    let failure = Client::new(&config)
        .get_security_group(
            &RequestContext::new().0,
            GetSecurityGroupInput::new("group-1"),
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotFound));
    assert_eq!(failure.error().api_error().unwrap().status(), None);
    assert!(crate::confirms_absence(
        failure.error(),
        "network.GetSecurityGroup",
        "GET",
        "v2/{}/secgroups/{}"
    ));
}

#[tokio::test]
async fn route_inventory_invalid_response_keeps_safe_diagnostics() {
    protected_inventory_invalid_response_keeps_safe_diagnostics(false).await;
}

#[tokio::test]
async fn vpn_inventory_invalid_response_keeps_safe_diagnostics() {
    protected_inventory_invalid_response_keeps_safe_diagnostics(true).await;
}

async fn protected_inventory_invalid_response_keeps_safe_diagnostics(vpn: bool) {
    {
        let server = Server::start(vec![response(
            "403 Forbidden",
            r#"{"code":"InvalidResponse","message":"provider detail"}"#,
        )]);
        let product = if vpn {
            Product::Vnetwork
        } else {
            Product::Vserver
        };
        let config = Config::new(with_product_loopback(
            product,
            options().with_project_id("proj-1".into()),
            &server,
        ))
        .unwrap();
        let client = Client::new(&config);
        let error = if vpn {
            client
                .list_vpn_connections(&RequestContext::new().0, ListVpnConnectionsInput::default())
                .await
                .unwrap_err()
                .into_parts()
                .0
        } else {
            client
                .get_route_table(&RequestContext::new().0, GetRouteTableInput::new("route-1"))
                .await
                .unwrap_err()
                .into_parts()
                .0
        };
        assert_eq!(error.class(), ErrorClass::PermissionDenied);
        let api = error.api_error().unwrap();
        assert_eq!(
            api.code(),
            if vpn { "Forbidden" } else { "InvalidResponse" }
        );
        assert_eq!(
            api.message(),
            if vpn {
                "VPN request failed; server details withheld"
            } else {
                "security group response withheld"
            }
        );
        assert_eq!(server.requests(), 1);
    }
}
