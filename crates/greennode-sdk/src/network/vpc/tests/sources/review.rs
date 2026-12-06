use super::*;

#[tokio::test]
async fn subnet_delete_rejects_unproven_acl_404() {
    let mut replies = subnet_preflights([ORDINARY; 2]);
    replies.push(Response::RawClose(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
    ));
    let server = Server::start(replies);
    let mut input = DeleteSubnetInput::new("vpc-1", "subnet-1");
    input.no_wait = true;
    let failure = client(&server)
        .delete_subnet(&RequestContext::new().0, input)
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.error().api_error().unwrap().status(), None);
    assert_eq!(failure.error().http_status(), None);
    assert!(failure.error().receipt_refused());
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 6);
}

#[tokio::test]
async fn subnet_delete_truncated_acl_detail_keeps_dependency_error() {
    for (status, observed) in [
        ("200 OK", http::StatusCode::OK),
        ("403 Forbidden", http::StatusCode::FORBIDDEN),
        (
            "500 Internal Server Error",
            http::StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        let mut replies = subnet_preflights([ORDINARY; 2]);
        let response = format!("HTTP/1.1 {status}\r\nContent-Length: 9\r\n\r\n{{}}");
        replies.push(Response::RawClose(response.into_bytes()));
        let server = Server::start(replies);
        let failure = client(&server)
            .delete_subnet(
                &RequestContext::new().0,
                DeleteSubnetInput::new("vpc-1", "subnet-1"),
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 6);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(failure.error().class(), ErrorClass::Api);
        let api = failure.error().api_error().unwrap();
        assert_eq!(api.code(), "");
        assert_eq!(api.status(), None);
        assert_eq!(failure.error().http_status(), Some(observed));
        assert!(failure.error().receipt_refused());
        assert!(
            api.message()
                .contains("could not confirm a network ACL does not hold the subnet")
        );
    }
}

#[tokio::test]
async fn subnet_delete_truncated_response_stops_before_inventory() {
    let server = Server::start(vec![
        reply("200 OK", SUBNET),
        reply("200 OK", "[]"),
        reply("200 OK", EMPTY),
        reply("200 OK", EMPTY),
        reply("200 OK", EMPTY),
        Response::RawClose(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
        ),
    ]);
    let failure = client(&server)
        .delete_subnet(
            &RequestContext::new().0,
            DeleteSubnetInput::new("vpc-1", "subnet-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 6);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert!(failure.error().receipt_refused());
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}

#[tokio::test]
async fn acl_delete_truncated_response_stops_before_inventory() {
    let server = Server::start(vec![
        reply("200 OK", ACL_DETAIL),
        Response::RawClose(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
        ),
    ]);
    let failure = client(&server)
        .delete_network_acl(
            &RequestContext::new().0,
            crate::network::DeleteNetworkAclInput {
                network_acl_id: "acl-2".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert!(failure.error().receipt_refused());
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}

#[tokio::test]
async fn subnet_delete_rechecks_classified_5xx_before_inventory() {
    for (after, extra, requests) in [(6, ORDINARY, 7), (6, LATE, 6), (5, LATE, 6)] {
        let server = Server::start(vec![
            reply("200 OK", SUBNET),
            reply("200 OK", "[]"),
            reply("200 OK", EMPTY),
            reply("200 OK", EMPTY),
            reply("200 OK", EMPTY),
            reply(
                "500 Internal Server Error",
                &json!({"code":"E500","message":"service error","ignored":extra}).to_string(),
            ),
            reply("200 OK", "[]"),
        ]);
        let mut input = DeleteSubnetInput::new("vpc-1", "subnet-1");
        input.no_wait = true;
        let result = rotating(&server, after)
            .delete_subnet(&RequestContext::new().0, input)
            .await;
        assert_eq!(server.requests(), requests);
        assert!(
            server.heads()[5].starts_with(b"DELETE /v2/proj-1/networks/vpc-1/subnets/subnet-1 ")
        );
        if extra == ORDINARY {
            assert!(server.heads()[6].starts_with(b"GET /v2/proj-1/networks/vpc-1/subnets "));
            assert!(result.is_ok());
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            let api = failure.error().api_error().unwrap();
            assert_eq!(api.status(), Some(500));
            assert_eq!(api.code(), "E500");
            assert!(failure.partial().is_none());
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn create_polls_withhold_partial_from_an_unsafe_pending_reply() {
    use crate::network::{CreateSecurityGroupInput, CreateVirtualIpAddressInput};
    let mut outcomes = Vec::new();
    let (ctx, _) = RequestContext::new();
    for extra in [ORDINARY, LATE] {
        let group = Server::start(vec![
            reply(
                "201 Created",
                r#"{"data":{"id":10,"uuid":"group-1","secgroupName":"test"}}"#,
            ),
            reply(
                "200 OK",
                &json!({"data":{"id":"group-1","status":"PENDING","ignored":extra}}).to_string(),
            ),
            reply("400 Bad Request", "{}"),
        ]);
        let vip = Server::start(vec![
            reply(
                "201 Created",
                r#"{"data":{"uuid":"vip-1","status":"PENDING"}}"#,
            ),
            reply(
                "200 OK",
                &json!({"data":{"uuid":"vip-1","status":"PENDING","ignored":extra}}).to_string(),
            ),
            reply("400 Bad Request", "{}"),
        ]);
        let group_error = rotating(&group, 2)
            .create_security_group(&ctx, CreateSecurityGroupInput::new("test"))
            .await
            .unwrap_err();
        let vip_error = rotating(&vip, 2)
            .create_virtual_ip_address(
                &ctx,
                CreateVirtualIpAddressInput::new("subnet-1", "test", "Active/Active"),
            )
            .await
            .unwrap_err();
        assert!(!format!("{group_error:?}{vip_error:?}").contains(LATE));
        outcomes.extend([
            (
                group.requests(),
                group_error.partial().is_some(),
                group_error.write_dispatch(),
            ),
            (
                vip.requests(),
                vip_error.partial().is_some(),
                vip_error.write_dispatch(),
            ),
        ]);
    }
    assert_eq!(
        outcomes,
        [
            (3, true, WriteDispatch::MayHaveBeenSent),
            (3, true, WriteDispatch::MayHaveBeenSent),
            (2, false, WriteDispatch::MayHaveBeenSent),
            (2, false, WriteDispatch::MayHaveBeenSent),
        ]
    );
}

#[tokio::test]
async fn create_polls_declare_acknowledgement_to_flow_check() {
    use crate::network::{CreateSecurityGroupInput, CreateVirtualIpAddressInput};
    use crate::testing::flow_check_scope;
    let (ctx, _) = RequestContext::new();
    let subnet = Server::start(vec![
        reply("200 OK", &format!(r#"{{"data":{SUBNET}}}"#)),
        reply("200 OK", SUBNET),
    ]);
    let group = Server::start(vec![
        reply(
            "201 Created",
            r#"{"data":{"id":10,"uuid":"group-1","secgroupName":"test"}}"#,
        ),
        reply("200 OK", r#"{"data":{"id":"group-1","status":"ACTIVE"}}"#),
    ]);
    let vip = Server::start(vec![
        reply(
            "201 Created",
            r#"{"data":{"uuid":"vip-1","status":"PENDING"}}"#,
        ),
        reply("200 OK", r#"{"data":{"uuid":"vip-1","status":"ACTIVE"}}"#),
    ]);
    let subnet_result = flow_check_scope(
        "create_subnet_acknowledgement",
        None,
        client(&subnet).create_subnet(
            &ctx,
            CreateSubnetInput::new("vpc-1", "zone-1", "subnet", "192.0.2.0/24"),
        ),
    )
    .await;
    let group_result = flow_check_scope(
        "create_group_acknowledgement",
        None,
        client(&group).create_security_group(&ctx, CreateSecurityGroupInput::new("test")),
    )
    .await;
    let vip_result = flow_check_scope(
        "create_vip_acknowledgement",
        None,
        client(&vip).create_virtual_ip_address(
            &ctx,
            CreateVirtualIpAddressInput::new("subnet-1", "test", "Active/Active"),
        ),
    )
    .await;
    assert_eq!(
        [
            (
                subnet.requests(),
                subnet_result.ok().map(|out| out.subnet.status)
            ),
            (
                group.requests(),
                group_result.ok().map(|out| out.security_group.status)
            ),
            (
                vip.requests(),
                vip_result.ok().map(|out| out.virtual_ip_address.status)
            ),
        ],
        [
            (2, Some("ACTIVE".into())),
            (2, Some("ACTIVE".into())),
            (2, Some("ACTIVE".into()))
        ]
    );
}

#[tokio::test]
async fn subnet_create_refuses_poll_when_the_acknowledgement_becomes_unsafe() {
    let mut ack: serde_json::Value = serde_json::from_str(SUBNET).unwrap();
    ack["ignored"] = json!(LATE);
    let server = Server::start(vec![reply("200 OK", &json!({"data": ack}).to_string())]);
    let (ctx, _) = RequestContext::new();
    let client = rotating(&server, 1);
    let failure = flow(
        "subnet_rotated_acknowledgement",
        client.create_subnet(
            &ctx,
            CreateSubnetInput::new("vpc-1", "zone-1", "subnet", "192.0.2.0/24"),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(
        failure
            .error()
            .detail::<crate::wire::product::operation::RefusedGuard>()
            .is_some()
    );
    assert!(failure.partial().is_none());
    assert!(!format!("{failure:?}").contains(LATE));
}

#[tokio::test]
#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
async fn inventory_source_decode_shares_the_response_budget() {
    use crate::network::inventory::{InventoryRead, InventoryStyle, Selection, bind_response};
    use crate::wire::product::{
        exit,
        guard::{ReceiptClass, SourceSet},
        response::ScanBudget,
    };

    let server = Server::start(vec![reply("200 OK", "{}"), reply("200 OK", "{}")]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    exit::scope(async {
        let mut evidence = client.request_evidence(&ctx).unwrap();
        let base = client.vserver_inventory_base().unwrap();
        let read = InventoryRead {
            id: "test.inventory",
            template: "v2/{}",
            style: InventoryStyle::Plain,
        };
        for passes in [1, 2] {
            let response = client
                .inventory_response(
                    &ctx,
                    base,
                    read,
                    Selection::path(&["proj-1"], &SourceSet::default()),
                    &mut evidence,
                )
                .await
                .unwrap();
            let result = bind_response(
                &response,
                read.id,
                ReceiptClass::Ordinary,
                &evidence,
                |_| {
                    for _ in 0..passes {
                        if !ScanBudget::for_decision(0).charge(48 << 10) {
                            return Err(Error::new(ErrorClass::InvalidInput));
                        }
                    }
                    Ok(())
                },
            );
            assert_eq!(result.is_ok(), passes == 1);
        }
    })
    .await;
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn list_all_security_group_rules_ignores_dropped_fields_in_flow_check() {
    let server = Server::start(vec![
        reply(
            "200 OK",
            r#"{"listData":[{"id":"sg-1"},{"id":"sg-2"}],"page":1,"pageSize":2,"totalPage":1,"totalItem":2}"#,
        ),
        reply(
            "200 OK",
            r#"{"data":[{"id":"rule-1"}],"projectId":"proj-1"}"#,
        ),
        reply("200 OK", r#"{"data":[{"id":"rule-2"}]}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let output = flow(
        "list_all_security_group_rules_dropped_project_id",
        client(&server)
            .list_all_security_group_rules(&ctx, ListAllSecurityGroupRulesInput::default()),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 3);
    assert_eq!(
        output
            .items
            .iter()
            .map(|rule| (rule.security_group_id.as_str(), rule.id.as_str()))
            .collect::<Vec<_>>(),
        [("sg-1", "rule-1"), ("sg-2", "rule-2")]
    );
}

#[tokio::test]
async fn mutation_decode_ignores_dropped_fields_in_flow_check() {
    use crate::network::UpdateVirtualIpAddressInput;

    let server = Server::start(vec![
        reply(
            "200 OK",
            r#"{"data":{"uuid":"vip-1","name":"old","status":"ACTIVE"}}"#,
        ),
        reply(
            "200 OK",
            r#"{"data":{"uuid":"vip-1","name":"new","status":"ACTIVE"},"projectId":"proj-1"}"#,
        ),
        reply(
            "200 OK",
            r#"{"data":{"uuid":"vip-1","name":"new","status":"ACTIVE"}}"#,
        ),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = UpdateVirtualIpAddressInput::new("vip-1");
    input.name = Some("new".into());
    let output = flow(
        "mutation_decode_dropped_project_id",
        client(&server).update_virtual_ip_address(&ctx, input),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 3);
    assert_eq!(output.virtual_ip_address.name, "new");
}

#[tokio::test]
async fn vpc_create_ignores_dropped_fields_in_flow_check() {
    let server = Server::start(vec![
        reply(
            "200 OK",
            &format!(r#"{{"data":{SUBNET},"projectId":"proj-1"}}"#),
        ),
        reply(
            "200 OK",
            r#"{"uuid":"subnet-2","networkUuid":"vpc-2","status":"ACTIVE"}"#,
        ),
    ]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let (created, read) = flow(
        "vpc_create_dropped_project_id",
        RequestContext::with_response_screening(async {
            let mut input = CreateSubnetInput::new("vpc-1", "zone-1", "subnet", "192.0.2.0/24");
            input.no_wait = true;
            let created = client.create_subnet(&ctx, input).await.unwrap();
            let read = client
                .get_subnet(&ctx, GetSubnetInput::new("vpc-2", "subnet-2"))
                .await
                .unwrap();
            (created, read)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert_eq!(created.subnet.uuid, "subnet-1");
    assert_eq!(read.subnet.uuid, "subnet-2");
}

#[tokio::test]
async fn route_table_delete_confirmation_failures_remain_not_settled_malformed() {
    route_table_delete_confirmation_failures_remain_not_settled(false).await;
}

#[tokio::test]
async fn route_table_delete_confirmation_failures_remain_not_settled_truncated() {
    route_table_delete_confirmation_failures_remain_not_settled(true).await;
}

async fn route_table_delete_confirmation_failures_remain_not_settled(truncated: bool) {
    let bad = if truncated {
        Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{}".to_vec())
    } else {
        reply("200 OK", "{")
    };
    let server = Server::start_with_probes(
        vec![
            reply(
                "200 OK",
                r#"{"data":{"uuid":"table-1","status":"ACTIVE","networkId":"vpc-1","routes":[]}}"#,
            ),
            reply("200 OK", r#"{"id":"vpc-1"}"#),
            reply("200 OK", "[]"),
            reply("202 Accepted", ""),
            bad,
        ],
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"proj-1","region":"hcm-3"}]}"#,
        )),
    );
    let failure = locked_rotating(&server, usize::MAX)
        .delete_route_table(
            &RequestContext::new().0,
            DeleteRouteTableInput::new("table-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 11);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        if truncated { "" } else { "InvalidResponse" }
    );
}

#[tokio::test]
async fn vpc_delete_confirmation_failures_remain_not_settled_malformed() {
    vpc_delete_confirmation_failures_remain_not_settled(false).await;
}

#[tokio::test]
async fn vpc_delete_confirmation_failures_remain_not_settled_truncated() {
    vpc_delete_confirmation_failures_remain_not_settled(true).await;
}

async fn vpc_delete_confirmation_failures_remain_not_settled(truncated: bool) {
    let bad = if truncated {
        Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{}".to_vec())
    } else {
        reply("200 OK", "{")
    };
    let server = Server::start_with_probes(
        vec![
            reply("200 OK", r#"{"id":"vpc-1"}"#),
            reply("200 OK", "[]"),
            reply("200 OK", ""),
            bad,
        ],
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"proj-1","region":"hcm-3"}]}"#,
        )),
    );
    let failure = locked_rotating(&server, usize::MAX)
        .delete_vpc(
            &RequestContext::new().0,
            crate::network::DeleteVpcInput::new("vpc-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 10);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        if truncated { "" } else { "InvalidResponse" }
    );
}

#[tokio::test]
async fn acl_fallback_capture_refusal_preserves_original_error() {
    let server = Server::start(vec![reply(
        "500 Internal Server Error",
        r#"{"code":"E500","message":"service error"}"#,
    )]);
    crate::wire::product::exit::scope(async {
        let filler = crate::wire::product::evidence::Evidence::new();
        let _held: Vec<_> = (0..512)
            .map(|_| filler.retain_test_receipt("test.occupy", b"{}").unwrap())
            .collect();
        let failure = client(&server)
            .get_network_acl(
                &RequestContext::new().0,
                crate::network::GetNetworkAclInput::new("acl-1"),
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 1);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
        assert_eq!(failure.error().class(), ErrorClass::Api);
        assert_eq!(failure.error().api_error().unwrap().code(), "E500");
    })
    .await;
}

#[tokio::test]
async fn truncated_table_delete_preflight_keeps_invalid_response() {
    truncated_network_delete_preflight_keeps_invalid_response(false).await;
}

#[tokio::test]
async fn truncated_vpc_delete_preflight_keeps_invalid_response() {
    truncated_network_delete_preflight_keeps_invalid_response(true).await;
}

async fn truncated_network_delete_preflight_keeps_invalid_response(vpc: bool) {
    let server = Server::start_with_probes(
        vec![Response::RawClose(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
        )],
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"proj-1","region":"hcm-3"}]}"#,
        )),
    );
    let client = locked_rotating(&server, usize::MAX);
    let (error, dispatch) = if vpc {
        let (error, _, dispatch) = client
            .delete_vpc(
                &RequestContext::new().0,
                crate::network::DeleteVpcInput::new("vpc-1"),
            )
            .await
            .unwrap_err()
            .into_parts();
        (error, dispatch)
    } else {
        let (error, _, dispatch) = client
            .delete_route_table(
                &RequestContext::new().0,
                DeleteRouteTableInput::new("table-1"),
            )
            .await
            .unwrap_err()
            .into_parts();
        (error, dispatch)
    };
    assert_eq!(dispatch, WriteDispatch::NotSent);
    assert_eq!(error.class(), ErrorClass::Api);
    assert_eq!(error.api_error().unwrap().code(), "InvalidResponse");
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn acl_invalid_response_keeps_withheld_diagnostic() {
    let server = Server::start(vec![reply(
        "403 Forbidden",
        r#"{"code":"InvalidResponse","message":"provider detail"}"#,
    )]);
    let failure = client(&server)
        .get_network_acl(
            &RequestContext::new().0,
            crate::network::GetNetworkAclInput::new("acl-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
    assert_eq!(failure.error().class(), ErrorClass::PermissionDenied);
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.code(), "InvalidResponse");
    assert_eq!(api.message(), "security group response withheld");
}

#[tokio::test]
async fn subnet_create_confirmation_failures_remain_not_settled() {
    for truncated in [false, true] {
        let bad = if truncated {
            Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{}".to_vec())
        } else {
            reply("200 OK", "{")
        };
        let server = Server::start(vec![
            reply("200 OK", &format!(r#"{{"data":{SUBNET}}}"#)),
            bad,
        ]);
        let failure = client(&server)
            .create_subnet(
                &RequestContext::new().0,
                CreateSubnetInput::new("vpc-1", "zone-1", "subnet", "192.0.2.0/24"),
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(failure.error().class(), ErrorClass::NotSettled);
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            if truncated { "" } else { "InvalidResponse" }
        );
    }
}
