mod locked;
use locked::locked_rotating;
mod review;

use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use serde_json::json;

use super::*;
use crate::network::{
    CreateSubnetInput, DeleteRouteTableInput, DeleteSecurityGroupInput, DeleteSubnetInput,
    DeleteVirtualIpAddressInput, SetVpcDhcpOptionsInput,
};
use crate::{CredentialsProvider, Error, Failure, Token, WriteDispatch};

const LATE: &str = "synthetic-late-network-bearer";
const ORDINARY: &str = "unused-fixture-field";
const SUBNET: &str = r#"{"uuid":"subnet-1","networkUuid":"vpc-1","status":"ACTIVE"}"#;
const EMPTY: &str = r#"{"listData":[],"page":1,"pageSize":1,"totalPage":0,"totalItem":0}"#;
const ACL_DETAIL: &str = r#"{"data":{"uuid":"acl-2","status":"ACTIVE","interfaceNetworkUuid":"vpc-1","defaultAcl":false,"subnetAssociationList":[],"aclPolicyRules":[]}}"#;

struct Rotating {
    attempts: AtomicUsize,
    after: usize,
}

impl CredentialsProvider for Rotating {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            let value = if self.attempts.fetch_add(1, Ordering::SeqCst) >= self.after {
                LATE
            } else {
                "synthetic-first-network-bearer"
            };
            Ok(Token::new(Secret::new(value), None))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn rotating(server: &Server, after: usize) -> Client {
    let config = Config::new(with_product_loopback(
        Product::Vserver,
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_project_id("proj-1".into())
            .with_clock(crate::testing::retry_clock())
            .with_credentials_provider(Arc::new(Rotating {
                attempts: AtomicUsize::new(0),
                after,
            })),
        server,
    ))
    .unwrap();
    Client::new(&config)
}

async fn flow<T>(name: &'static str, operation: impl Future<Output = T>) -> T {
    crate::wire::product::exit::flow::fixture_scope(name, None, operation).await
}

fn observed<T>(result: Result<T, Failure<T>>) -> Option<(bool, WriteDispatch)> {
    result.err().map(|failure| {
        let error = failure.error();
        assert!(!format!("{error:?}").contains(LATE));
        (
            error.has_identity(ErrorClass::InvalidInput),
            failure.write_dispatch(),
        )
    })
}

fn subnet_preflights(extra: [&str; 2]) -> Vec<Response> {
    vec![
        reply("200 OK", SUBNET),
        reply("200 OK", "[]"),
        reply("200 OK", EMPTY),
        reply("200 OK", EMPTY),
        reply(
            "200 OK",
            &json!({"listData":[
                {"uuid":"acl-1","networkId":"vpc-1","ignored":extra[0]},
                {"uuid":"acl-2","networkId":"vpc-1","ignored":extra[1]}
            ],"page":1,"pageSize":2,"totalPage":1,"totalItem":2})
            .to_string(),
        ),
    ]
}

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
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 6);
}

#[tokio::test]
async fn subnet_acl_fallback_sources_are_rechecked_before_delete() {
    for (trigger, page, expected) in [
        (ORDINARY, ORDINARY, 8),
        (LATE, ORDINARY, 7),
        (ORDINARY, LATE, 7),
    ] {
        let server = Server::start(vec![
            reply("200 OK", SUBNET),
            reply("200 OK", "[]"),
            reply("200 OK", EMPTY),
            reply("200 OK", EMPTY),
            reply("200 OK", r#"{"listData":[{"uuid":"acl-1","networkId":"vpc-1"}],"page":1,"pageSize":1,"totalPage":1,"totalItem":1}"#),
            reply("500 Internal Server Error", &json!({"message": trigger}).to_string()),
            reply("200 OK", &json!({"listData": [], "page": 1, "pageSize": 1, "totalPage": 0, "totalItem": 0, "ignored": page}).to_string()),
            reply("200 OK", ""),
        ]);
        let client = rotating(&server, 7);
        let mut input = DeleteSubnetInput::new("vpc-1", "subnet-1");
        input.no_wait = true;
        let result = flow(
            "subnet_acl_fallback_sources_are_rechecked_before_delete",
            client.delete_subnet(&RequestContext::new().0, input),
        )
        .await;
        assert_eq!(server.requests(), expected);
        assert_eq!(result.is_ok(), expected == 8);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn network_fanout_rechecks_parent() {
    let mut outcomes = Vec::new();
    for extra in [ORDINARY, LATE] {
        let parents = |key: &str, id: &str| {
            reply(
                "200 OK",
                &json!({"listData":[{(key):id,"ignored":extra}],"page":1,"pageSize":1,
                    "totalPage":1,"totalItem":1})
                .to_string(),
            )
        };
        let subnet = Server::start(vec![parents("id", "vpc-1"), reply("200 OK", "[]")]);
        let group = Server::start(vec![
            parents("id", "sg-1"),
            reply("200 OK", r#"{"data":[]}"#),
        ]);
        let vip = Server::start(vec![
            parents("uuid", "vip-1"),
            reply("200 OK", r#"{"data":[]}"#),
        ]);
        let (ctx, _) = RequestContext::new();
        let subnet_client = rotating(&subnet, 1);
        let group_client = rotating(&group, 1);
        let vip_client = rotating(&vip, 1);
        let subnet_out = flow(
            "network_subnet_fanout",
            subnet_client.list_subnets(&ctx, ListSubnetsInput::default()),
        )
        .await;
        let group_out = flow(
            "network_group_fanout",
            group_client
                .list_all_security_group_rules(&ctx, ListAllSecurityGroupRulesInput::default()),
        )
        .await;
        let vip_out = flow(
            "network_vip_fanout",
            vip_client.list_all_virtual_ip_address_address_pairs(&ctx, Default::default()),
        )
        .await;
        outcomes.extend([
            (subnet.requests(), observed(subnet_out)),
            (group.requests(), observed(group_out)),
            (vip.requests(), observed(vip_out)),
        ]);
    }
    assert_eq!(
        outcomes,
        [
            (2, None),
            (2, None),
            (2, None),
            (1, Some((true, WriteDispatch::NotAWrite))),
            (1, Some((true, WriteDispatch::NotAWrite))),
            (1, Some((true, WriteDispatch::NotAWrite))),
        ]
    );
}

#[tokio::test]
async fn vpc_preflight_rechecks_request_source() {
    let table = Server::start_with_probes(
        vec![
            reply(
                "200 OK",
                &json!({"data":{"uuid":"table-1","status":"ACTIVE",
            "networkId":"vpc-1","routes":[],"ignored":LATE}})
                .to_string(),
            ),
            reply("200 OK", r#"{"id":"vpc-1"}"#),
            reply("200 OK", "[]"),
            reply("200 OK", ""),
        ],
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"proj-1","region":"hcm-3"}]}"#,
        )),
    );
    let dhcp = Server::start(vec![
        reply(
            "200 OK",
            &json!({"id":"vpc-1","dnsStatus":"DISABLED",
            "dhcpOptionId":"dhcp-old","ignored":LATE})
            .to_string(),
        ),
        reply("200 OK", r#"{"uuid":"dhcp-old","name":"old"}"#),
        reply(
            "200 OK",
            r#"{"uuid":"dhcp-new","name":"new","status":"ACTIVE"}"#,
        ),
        reply("200 OK", ""),
        reply("200 OK", r#"{"id":"vpc-1","dhcpOptionId":"dhcp-new"}"#),
    ]);
    let mut replies = subnet_preflights([LATE, ORDINARY]);
    replies.push(reply("404 Not Found", "{}"));
    let first_acl = Server::start(replies);
    let mut replies = subnet_preflights([ORDINARY, LATE]);
    replies.extend([
        reply("404 Not Found", "{}"),
        reply("200 OK", ACL_DETAIL),
        reply("200 OK", ""),
    ]);
    let second_acl = Server::start(replies);
    let (ctx, _) = RequestContext::new();
    let mut route_input = DeleteRouteTableInput::new("table-1");
    route_input.no_wait = true;
    let table_out = locked_rotating(&table, 3)
        .delete_route_table(&ctx, route_input)
        .await;
    let dhcp_out = rotating(&dhcp, 1)
        .set_vpc_dhcp_options(&ctx, SetVpcDhcpOptionsInput::new("vpc-1", "dhcp-new"))
        .await;
    let mut subnet_input = DeleteSubnetInput::new("vpc-1", "subnet-1");
    subnet_input.no_wait = true;
    let first_out = rotating(&first_acl, 5)
        .delete_subnet(&ctx, subnet_input.clone())
        .await;
    let second_out = rotating(&second_acl, 6)
        .delete_subnet(&ctx, subnet_input)
        .await;
    assert_eq!(
        [
            (table.requests(), observed(table_out)),
            (dhcp.requests(), observed(dhcp_out)),
            (first_acl.requests(), observed(first_out)),
            (second_acl.requests(), observed(second_out)),
        ],
        [3, 1, 5, 6].map(|count| (count, Some((true, WriteDispatch::NotSent))))
    );
    let heads = table.heads();
    let expected = [
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /v2/proj-1/route-table/table-1 ",
    ];
    assert_eq!(heads.len(), expected.len());
    for (head, path) in heads.iter().zip(expected) {
        assert!(head.starts_with(path.as_bytes()));
    }
}

#[tokio::test]
async fn subnet_acl_walk_rechecks_earlier_clean_404() {
    let mut replies = subnet_preflights([ORDINARY; 2]);
    replies.extend([
        reply("404 Not Found", &json!({"message":LATE}).to_string()),
        reply("200 OK", ACL_DETAIL),
        reply("200 OK", ""),
    ]);
    let server = Server::start(replies);
    let mut input = DeleteSubnetInput::new("vpc-1", "subnet-1");
    input.no_wait = true;
    let result = rotating(&server, 6)
        .delete_subnet(&RequestContext::new().0, input)
        .await;
    assert_eq!(
        (server.requests(), observed(result)),
        (6, Some((true, WriteDispatch::NotSent)))
    );
    assert!(server.heads()[5].starts_with(b"GET /v2/proj-1/network-acl/acl-1 "));
}

#[tokio::test]
async fn subnet_poll_rechecks_earlier_clean_404_after_dispatch() {
    let server = Server::start(vec![
        reply("200 OK", &format!(r#"{{"data":{SUBNET}}}"#)),
        reply("404 Not Found", &json!({"message":LATE}).to_string()),
        reply("200 OK", SUBNET),
    ]);
    let result = rotating(&server, 2)
        .create_subnet(
            &RequestContext::new().0,
            CreateSubnetInput::new("vpc-1", "zone-1", "subnet", "192.0.2.0/24"),
        )
        .await;
    assert_eq!(
        (server.requests(), observed(result)),
        (2, Some((true, WriteDispatch::MayHaveBeenSent)))
    );
    assert!(server.heads()[0].starts_with(b"POST /v2/proj-1/networks/vpc-1/subnets "));
    assert!(server.heads()[1].starts_with(b"GET /v2/proj-1/networks/vpc-1/subnets/subnet-1 "));
}

#[tokio::test]
async fn acl_fallback_rechecks_classified_5xx() {
    let mut outcomes = Vec::new();
    for (after, extra, expected_count, class) in [
        (3, ORDINARY, 3, ErrorClass::NotFound),
        (1, LATE, 1, ErrorClass::Api),
        (2, LATE, 2, ErrorClass::Api),
        (0, LATE, 1, ErrorClass::Api),
    ] {
        let server = Server::start(vec![
            reply(
                "500 Internal Server Error",
                &json!({"code":"E500","message":extra}).to_string(),
            ),
            reply(
                "200 OK",
                r#"{"listData":[{"uuid":"other-1"}],"page":1,"pageSize":1,"totalPage":2,"totalItem":2}"#,
            ),
            reply(
                "200 OK",
                r#"{"listData":[{"uuid":"other-2"}],"page":2,"pageSize":1,"totalPage":2,"totalItem":2}"#,
            ),
        ]);
        let client = rotating(&server, after);
        let ctx = RequestContext::new().0;
        let failure = flow(
            "acl_fallback_rechecks_classified_5xx",
            client.get_network_acl(&ctx, GetNetworkAclInput::new("acl-1")),
        )
        .await
        .unwrap_err();
        assert!(!format!("{failure:?}").contains(LATE));
        outcomes.push((
            (server.requests(), failure.error().class()),
            (expected_count, class),
        ));
    }
    for (actual, expected) in outcomes {
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn declared_absence_requires_the_exact_complete_target() {
    use super::super::{subnets::GET_SUBNET, wire::Reads};
    use crate::wire::product::{absence::AbsenceRoute, exit};

    const ROUTE: &str = "v2/{}/networks/{}/subnets/{}";
    const TARGET: AbsenceRoute = AbsenceRoute::in_project("network.GetSubnet", "GET", ROUTE);
    let server = Server::start(vec![reply("404 Not Found", "{}")]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    exit::scope(async {
        let error = Reads::new(&client, &ctx)
            .unwrap()
            .get::<Subnet>(GET_SUBNET, &["vpc-1", "subnet-1"])
            .await
            .unwrap_err();
        assert!(
            error
                .absence_sources(TARGET, &["vpc-1", "subnet-1"])
                .unwrap()
                .is_some()
        );
        assert!(
            error
                .absence_sources(TARGET, &["vpc-1", "subnet-2"])
                .unwrap()
                .is_none()
        );
        assert!(
            error
                .absence_sources(TARGET, &["subnet-1"])
                .unwrap()
                .is_none()
        );
        let wrong_method = AbsenceRoute::in_project("network.GetSubnet", "DELETE", ROUTE);
        assert!(
            error
                .absence_sources(wrong_method, &["vpc-1", "subnet-1"])
                .unwrap()
                .is_none()
        );
    })
    .await;
}
#[tokio::test]
async fn acl_server_error_requires_complete_absence_before_not_found() {
    for (trigger, inventory, class, calls) in [
        (
            "service error",
            reply(
                "200 OK",
                r#"{"listData":[],"page":1,"pageSize":1,"totalPage":0,"totalItem":0}"#,
            ),
            ErrorClass::NotFound,
            2,
        ),
        (
            "service error",
            reply(
                "200 OK",
                r#"{"listData":[{"uuid":"acl_1","id":"other"}],"page":1,"pageSize":1,"totalPage":1,"totalItem":1}"#,
            ),
            ErrorClass::Api,
            2,
        ),
        (
            "service error",
            reply(
                "200 OK",
                r#"{"listData":[],"page":1,"pageSize":1,"totalPage":1,"totalItem":1}"#,
            ),
            ErrorClass::Api,
            2,
        ),
        (
            "service error",
            reply(
                "200 OK",
                r#"{"listData":[],"page":1,"pageSize":1,"totalPage":0,"totalItem":0,"ignored":"toy%2Dcredential"}"#,
            ),
            ErrorClass::Api,
            2,
        ),
        (
            "service error",
            Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{}".to_vec()),
            ErrorClass::Api,
            2,
        ),
        (
            "toy%2Dcredential",
            reply(
                "200 OK",
                r#"{"listData":[],"page":1,"pageSize":1,"totalPage":0,"totalItem":0}"#,
            ),
            ErrorClass::Api,
            1,
        ),
    ] {
        let server = Server::start(vec![
            reply(
                "500 Internal Server Error",
                &serde_json::json!({"code":"E500","message":trigger}).to_string(),
            ),
            inventory,
        ]);
        let (ctx, _) = RequestContext::new();
        let error = client(&server)
            .get_network_acl(&ctx, GetNetworkAclInput::new("acl-1"))
            .await
            .unwrap_err();
        assert_eq!(error.error().class(), class);
        if class == ErrorClass::Api {
            let api = error.error().api_error().unwrap();
            assert_eq!(
                (api.status(), api.code(), api.message()),
                (Some(500), "E500", "security group response withheld")
            );
        }
        let heads = server.heads();
        assert_eq!(heads.len(), calls);
        assert!(heads[0].starts_with(b"GET /v2/proj-1/network-acl/acl-1 "));
        if calls == 2 {
            assert!(
                heads[1].starts_with(b"GET /v2/proj-1/network-acl/list?name=&page=1&size=10000 ")
            );
        }
    }
}

#[tokio::test]
async fn network_child_preflight_checks_group_and_vip_sources_before_read() {
    let group = Server::start(vec![
        reply(
            "200 OK",
            &json!({"data":{"id":"sg-1","ignored":LATE}}).to_string(),
        ),
        reply("200 OK", r#"{"data":[]}"#),
        reply("204 No Content", ""),
    ]);
    let vip = Server::start(vec![
        reply(
            "200 OK",
            &json!({"data":{"uuid":"vip-1","type":"private","ignored":LATE}}).to_string(),
        ),
        reply("200 OK", r#"{"data":[]}"#),
        reply("204 No Content", ""),
    ]);
    let (ctx, _) = RequestContext::new();
    let group_out = rotating(&group, 1)
        .delete_security_group(&ctx, DeleteSecurityGroupInput::new("sg-1"))
        .await;
    let vip_out = rotating(&vip, 1)
        .delete_virtual_ip_address(&ctx, DeleteVirtualIpAddressInput::new("vip-1"))
        .await;
    assert_eq!(
        [
            (group.requests(), observed(group_out)),
            (vip.requests(), observed(vip_out))
        ],
        [(1, Some((true, WriteDispatch::NotSent))); 2],
    );
}

#[tokio::test]
async fn acl_delete_rechecks_classified_5xx_before_inventory() {
    for extra in [ORDINARY, LATE] {
        let server = Server::start(vec![
            reply("200 OK", ACL_DETAIL),
            reply(
                "500 Internal Server Error",
                &json!({"code":"E500","message":"service error","ignored":extra}).to_string(),
            ),
            reply("200 OK", EMPTY),
        ]);
        let result = rotating(&server, 2)
            .delete_network_acl(
                &RequestContext::new().0,
                crate::network::DeleteNetworkAclInput {
                    network_acl_id: "acl-2".into(),
                },
            )
            .await;
        if extra == LATE {
            assert_eq!(server.requests(), 2);
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().api_error().unwrap().status(), Some(500));
            assert_eq!(failure.error().api_error().unwrap().code(), "E500");
            assert!(failure.partial().is_none());
            assert!(!format!("{failure:?}").contains(LATE));
        } else {
            assert_eq!(server.requests(), 3);
            assert!(result.is_ok());
        }
        let heads = server.heads();
        assert!(heads[0].starts_with(b"GET /v2/proj-1/network-acl/acl-2 "));
        assert!(heads[1].starts_with(b"DELETE /v2/proj-1/network-acl/acl-2 "));
        if extra == ORDINARY {
            assert!(
                heads[2].starts_with(b"GET /v2/proj-1/network-acl/list?name=&page=1&size=10000 ")
            );
        }
    }
}

#[tokio::test]
async fn exposure_rules_recheck_the_group_identity_source() {
    for (extra, requests) in [(ORDINARY, 2), (LATE, 1)] {
        let group = json!({"data":{"id":"sg-1","ignored":extra}}).to_string();
        let server = Server::start(vec![
            reply("200 OK", &group),
            reply("200 OK", r#"{"data":[{"id":"rule-1"}]}"#),
        ]);
        let client = rotating(&server, 1);
        let (ctx, _) = RequestContext::new();
        let result = flow(
            "floating_ip_exposure_group_identity",
            RequestContext::with_response_screening(async {
                crate::network::read_security_group_exposure_with_sources(
                    &client.session,
                    &ctx,
                    "sg-1",
                    &mut crate::wire::product::evidence::Evidence::for_write(),
                    None,
                    1,
                    &crate::wire::product::guard::SourceSet::default(),
                )
                .await
                .map(|(output, _)| output)
            }),
        )
        .await;
        assert_eq!(server.requests(), requests);
        if extra == LATE {
            let Err(error) = result else {
                panic!("exposure accepted a reflected group receipt");
            };
            assert!(error.has_identity(ErrorClass::InvalidInput));
            assert!(!format!("{error:?}").contains(LATE));
        } else {
            let Ok(output) = result else {
                panic!("clean exposure should succeed");
            };
            assert_eq!(output.rules.len(), 1);
        }
    }
}

#[tokio::test]
async fn exposure_carries_incoming_sources_into_both_reads() {
    use crate::network::read_security_group_exposure_with_sources;
    use crate::wire::product::{evidence::Evidence, guard::SourceSet};

    for (group_extra, rule_extra, rotate_after, requests) in [
        (ORDINARY, ORDINARY, 3, 4),
        (LATE, ORDINARY, 2, 2),
        (ORDINARY, LATE, 2, 2),
        (LATE, ORDINARY, 3, 3),
        (ORDINARY, LATE, 3, 3),
    ] {
        let group = json!({"data":{"id":"sg-1","ignored":group_extra}}).to_string();
        let rules = json!({"data":[{"id":"rule-1","ignored":rule_extra}]}).to_string();
        let server = Server::start(vec![
            reply("200 OK", &group),
            reply("200 OK", &rules),
            reply("200 OK", r#"{"data":{"id":"sg-2"}}"#),
            reply("200 OK", r#"{"data":[{"id":"rule-2"}]}"#),
        ]);
        let client = rotating(&server, rotate_after);
        let (ctx, _) = RequestContext::new();
        let result = flow(
            "floating_ip_exposure_prior_sources",
            RequestContext::with_response_screening(async {
                let mut evidence = Evidence::for_write();
                let Ok((_, sources)) = read_security_group_exposure_with_sources(
                    &client.session,
                    &ctx,
                    "sg-1",
                    &mut evidence,
                    None,
                    1,
                    &SourceSet::default(),
                )
                .await
                else {
                    panic!("the first exposure should succeed");
                };
                read_security_group_exposure_with_sources(
                    &client.session,
                    &ctx,
                    "sg-2",
                    &mut evidence,
                    None,
                    1,
                    &sources,
                )
                .await
            }),
        )
        .await;
        assert_eq!(server.requests(), requests);
        if requests == 4 {
            assert!(result.is_ok());
        } else {
            let Err(error) = result else {
                panic!("exposure accepted a reflected prior receipt");
            };
            assert!(error.has_identity(ErrorClass::InvalidInput));
            assert!(!format!("{error:?}").contains(LATE));
        }
    }
}
