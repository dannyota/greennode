use super::{LATER, rotated_options};
use crate::WriteDispatch;
use crate::network::tests::{paid_writes::NO_NATS, *};
use crate::testing::{clock_advancing_on_sleep, with_write_loopback};
use std::{sync::Arc, time::Duration};

const PROJECT: &str = "pro-00000000-0000-0000-0000-000000000001";
const ZONE: &str = "66b500000000000000000001";
const NAT_ROW: &str = include_str!("../../../tests/fixtures/network/nat_write_inventory.json");
const BILLING_ROW: &str = r#"{"code":200,"data":{"data":[{"product":"vserver","artifactType":"nat","artifactId":"nat-1","status":"active","billingType":"PREPAID","channel":3,"renewType":"MANUAL","renewPeriod":null,"billingElements":[{"sku":"nat.s-standard","quantity":1}]}]}}"#;

fn script(status: &str, acknowledgement: &str, polls: &[&str]) -> Server {
    let vpc = include_str!("../../../tests/fixtures/network/nat_quote_vpcs.json")
        .replace("proj-1", PROJECT)
        .replace("zone-1", ZONE)
        .replace("az-1", "az-home");
    Server::start(
        [
            include_str!("../../../tests/fixtures/network/nat_quote_whitelist.json"),
            include_str!("../../../tests/fixtures/network/list_nat_zones.json"),
            include_str!("../../../tests/fixtures/network/list_nat_packages.json"),
            &vpc,
            NO_NATS,
            include_str!("../../../tests/fixtures/network/quote_create_nat.json"),
        ]
        .into_iter()
        .map(|body| response("200 OK", body))
        .chain([response(status, acknowledgement)])
        .chain(polls.iter().map(|body| response("200 OK", body)))
        .collect(),
    )
}

fn client(network: &Server, billing: &Server, rotate_after: usize) -> Client {
    let options = rotated_options(rotate_after)
        .with_clock(Arc::new(clock_advancing_on_sleep(
            crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
            Duration::from_secs(5),
        )))
        .with_project_id(PROJECT.into());
    let options = with_write_loopback(Product::Vnetwork, options, network);
    let options = with_write_loopback(Product::Billing, options, billing);
    Client::new(&Config::new(options).unwrap())
}

fn order() -> CreateNatInstanceInput {
    let mut input = CreateNatInstanceInput::new("example", ZONE, "az-1", "package-1", "vpc-1");
    input.max_price = 712400.0;
    input
}

fn candidate(status: &str, extra: &str) -> String {
    let mut page: serde_json::Value = serde_json::from_str(NAT_ROW).unwrap();
    page["data"][0]["status"] = serde_json::json!(status);
    page["data"][0]["ignored"] = serde_json::json!(extra);
    page.to_string()
}

#[tokio::test]
async fn nat_conflict_rechecks_the_inventory_that_authorizes_settlement() {
    for extra in ["ordinary fixture value", LATER] {
        let first = candidate("ACTIVE", extra);
        let network = script("409 Conflict", "{}", &[&first, NAT_ROW]);
        let billing = Server::start(vec![response("200 OK", BILLING_ROW)]);
        let failure = client(&network, &billing, 8)
            .create_nat_instance(&RequestContext::new().0, order())
            .await
            .unwrap_err();
        let clean = extra != LATER;
        assert_eq!(
            (network.requests(), billing.requests()),
            (8 + usize::from(clean), usize::from(clean))
        );
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.error().has_class(ErrorClass::NotSettled));
    }
}

#[tokio::test]
async fn nat_poll_keeps_candidate_proof_when_an_inventory_omits_it() {
    for extra in ["ordinary fixture value", LATER] {
        let first = candidate("PROVISIONING", extra);
        let network = script(
            "201 Created",
            r#"{"success":true,"code":0}"#,
            &[&first, NO_NATS, NAT_ROW],
        );
        let billing = Server::start(vec![response("200 OK", BILLING_ROW)]);
        let result = client(&network, &billing, 9)
            .create_nat_instance(&RequestContext::new().0, order())
            .await;
        let clean = extra != LATER;
        assert_eq!(
            (network.requests(), billing.requests()),
            (9 + usize::from(clean), usize::from(clean))
        );
        if clean {
            assert_eq!(result.unwrap().auto_renew, Some(false));
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(failure.error().has_class(ErrorClass::NotSettled));
        }
    }
}
