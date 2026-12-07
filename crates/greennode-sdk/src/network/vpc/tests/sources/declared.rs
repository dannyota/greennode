use super::super::super::{
    policy::{GET_ACL, parse_acl},
    wire::{FallbackTarget, Reads, fallback_sources},
};
use super::*;
use crate::wire::product::{exit, operation::RequestTarget};
use http::Method;

const ACL_ROUTE: &str = "v2/{}/network-acl/{}";
const ACL_OPERATION: &str = "network.GetNetworkACL";
const E500: &str = r#"{"code":"E500","message":"service error"}"#;

async fn acl_failure(server: &Server, id: &str) -> Error {
    let client = client(server);
    let ctx = RequestContext::new().0;
    Reads::new(&client, &ctx)
        .unwrap()
        .decode(GET_ACL, &[id], |raw| parse_acl(raw, id))
        .await
        .unwrap_err()
}

#[tokio::test]
async fn declared_server_error_supplies_sources_only_for_its_target() {
    let server = Server::start(vec![reply("500 Internal Server Error", E500)]);
    let probe = client(&server);
    let base = probe.session.endpoints().vserver.as_ref().unwrap();
    exit::scope(async {
        let error = acl_failure(&server, "acl-1").await;
        assert_eq!(server.requests(), 1);
        assert_eq!(error.api_error().unwrap().code(), "E500");
        assert!(fallback_sources(&error).unwrap().is_some());
        let other_targets = [
            (
                ACL_OPERATION,
                Method::GET,
                &["proj-1", "acl-2"][..],
                &[][..],
            ),
            (ACL_OPERATION, Method::DELETE, &["proj-1", "acl-1"], &[]),
            (
                "network.DeleteNetworkACL",
                Method::GET,
                &["proj-1", "acl-1"],
                &[],
            ),
            (
                ACL_OPERATION,
                Method::GET,
                &["proj-1", "acl-1"],
                &[("page", "1")],
            ),
            (ACL_OPERATION, Method::GET, &["proj-2", "acl-1"], &[]),
        ];
        let mut error = error;
        for (operation, method, path, query) in other_targets {
            let target =
                RequestTarget::new(base, operation, method, ACL_ROUTE, path, query).unwrap();
            error = error.with_private_detail(FallbackTarget(target));
            assert!(fallback_sources(&error).unwrap().is_none());
        }
    })
    .await;
}

#[tokio::test]
async fn declared_server_error_with_provider_invalid_response_code_reaches_inventory() {
    let server = Server::start(vec![
        reply(
            "500 Internal Server Error",
            r#"{"code":"InvalidResponse","message":"service error"}"#,
        ),
        reply("200 OK", EMPTY),
    ]);
    let failure = client(&server)
        .get_network_acl(
            &RequestContext::new().0,
            crate::network::GetNetworkAclInput::new("acl-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotFound);
    let heads = server.heads();
    assert_eq!(heads.len(), 2);
    assert!(heads[1].starts_with(b"GET /v2/proj-1/network-acl/list?name=&page=1&size=10000 "));
}

#[tokio::test]
async fn declared_server_error_with_provider_invalid_response_code_keeps_presence() {
    let server = Server::start(vec![
        reply(
            "500 Internal Server Error",
            r#"{"code":"InvalidResponse","message":"service error"}"#,
        ),
        reply(
            "200 OK",
            r#"{"listData":[{"uuid":"acl-1"}],"page":1,"pageSize":1,"totalPage":1,"totalItem":1}"#,
        ),
    ]);
    let failure = client(&server)
        .get_network_acl(
            &RequestContext::new().0,
            crate::network::GetNetworkAclInput::new("acl-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert_eq!(server.heads().len(), 2);
}

#[tokio::test]
async fn undeclared_statuses_supply_no_fallback_sources() {
    for status in ["403 Forbidden", "404 Not Found"] {
        let server = Server::start(vec![reply(status, E500)]);
        exit::scope(async {
            let error = acl_failure(&server, "acl-1").await;
            assert_eq!(server.requests(), 1);
            assert!(fallback_sources(&error).unwrap().is_none());
        })
        .await;
    }
}

#[tokio::test]
async fn declared_server_error_capture_refusal_keeps_original_error_and_no_sources() {
    let server = Server::start(vec![reply("500 Internal Server Error", E500)]);
    exit::scope(async {
        let filler = crate::wire::product::evidence::Evidence::new();
        let _held: Vec<_> = (0..512)
            .map(|_| filler.retain_test_receipt("test.occupy", b"{}").unwrap())
            .collect();
        let error = acl_failure(&server, "acl-1").await;
        assert_eq!(server.requests(), 1);
        assert_eq!(error.api_error().unwrap().code(), "E500");
        assert!(fallback_sources(&error).is_err());
    })
    .await;
}

#[tokio::test]
async fn subnet_delete_confirms_inventory_after_a_no_response_failure() {
    let server = Server::start(vec![
        reply("200 OK", SUBNET),
        reply("200 OK", "[]"),
        reply("200 OK", EMPTY),
        reply("200 OK", EMPTY),
        reply("200 OK", EMPTY),
        Response::Close,
        Response::Close,
        Response::Close,
        Response::Close,
        reply("200 OK", "[]"),
    ]);
    let mut input = DeleteSubnetInput::new("vpc-1", "subnet-1");
    input.no_wait = true;
    let result = rotating(&server, usize::MAX)
        .delete_subnet(&RequestContext::new().0, input)
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 10);
    assert!(server.heads()[8].starts_with(b"DELETE /v2/proj-1/networks/vpc-1/subnets/subnet-1 "));
    assert!(server.heads()[9].starts_with(b"GET /v2/proj-1/networks/vpc-1/subnets "));
}

#[tokio::test]
async fn subnet_delete_capture_refusal_keeps_original_error_and_skips_inventory() {
    let server = Server::start(vec![
        reply("200 OK", SUBNET),
        reply("200 OK", "[]"),
        reply("200 OK", EMPTY),
        reply("200 OK", EMPTY),
        reply("200 OK", EMPTY),
        reply("500 Internal Server Error", E500),
        reply("200 OK", "[]"),
    ]);
    exit::scope(async {
        let filler = crate::wire::product::evidence::Evidence::new();
        let _held: Vec<_> = (0..510)
            .map(|_| filler.retain_test_receipt("test.occupy", b"{}").unwrap())
            .collect();
        let mut input = DeleteSubnetInput::new("vpc-1", "subnet-1");
        input.no_wait = true;
        let failure = client(&server)
            .delete_subnet(&RequestContext::new().0, input)
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 6);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        let api = failure.error().api_error().unwrap();
        assert_eq!((api.code(), api.status()), ("E500", Some(500)));
        assert!(failure.partial().is_none());
        assert!(
            server.heads()[5].starts_with(b"DELETE /v2/proj-1/networks/vpc-1/subnets/subnet-1 ")
        );
    })
    .await;
}

#[tokio::test]
async fn acl_delete_capture_refusal_keeps_original_error_and_skips_inventory() {
    let server = Server::start(vec![
        reply("200 OK", ACL_DETAIL),
        reply("500 Internal Server Error", E500),
        reply("200 OK", EMPTY),
    ]);
    exit::scope(async {
        let filler = crate::wire::product::evidence::Evidence::new();
        let _held: Vec<_> = (0..511)
            .map(|_| filler.retain_test_receipt("test.occupy", b"{}").unwrap())
            .collect();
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
        let api = failure.error().api_error().unwrap();
        assert_eq!((api.code(), api.status()), ("E500", Some(500)));
        assert!(failure.partial().is_none());
        assert!(server.heads()[1].starts_with(b"DELETE /v2/proj-1/network-acl/acl-2 "));
    })
    .await;
}
