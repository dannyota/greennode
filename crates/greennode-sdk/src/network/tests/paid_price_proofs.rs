use super::paid_receipts::rotating_options;
use super::paid_writes::{ENDPOINT_REGIONS, ENDPOINT_ROW, NO_NATS, PAID_ENDPOINT, PAID_VPC};
use super::*;
use crate::WriteDispatch;
use crate::testing::with_write_loopback;

const PROJECT: &str = include_str!("../../../tests/fixtures/network/endpoint_quote_projects.json");
const PAID_PROJECT: &str = "pro-00000000-0000-0000-0000-000000000001";
const PAID_ZONE: &str = "66b500000000000000000001";
const QUOTE_ONLY_CREDENTIAL: &str = "quote-only-late-bearer";
const CLEAN_LATE_CREDENTIAL: &str = "clean-late-bearer";
const NAT_AUTO: &str = r#"{"code":200,"data":{"data":[{"product":"vserver","artifactType":"nat","artifactId":"nat-1","status":"active","billingType":"PREPAID","channel":3,"renewType":"AUTO-RENEW","renewPeriod":1,"billingElements":[{"sku":"nat.s-standard","quantity":1}]}]}}"#;
const NAT_MANUAL: &str = r#"{"code":200,"data":{"data":[{"product":"vserver","artifactType":"nat","artifactId":"nat-1","status":"active","billingType":"PREPAID","channel":3,"renewType":"MANUAL","renewPeriod":null,"billingElements":[{"sku":"nat.s-standard","quantity":1}]}]}}"#;

#[tokio::test]
async fn endpoint_order_rechecks_priced_quote_receipt_before_sending() {
    let quote_body = include_str!("../../../tests/fixtures/network/quote_create_nat.json")
        .replace("Success", QUOTE_ONLY_CREDENTIAL);
    for (late_bearer, should_send) in [
        ("712400.00", false),
        ("850000", false),
        (QUOTE_ONLY_CREDENTIAL, false),
        (CLEAN_LATE_CREDENTIAL, true),
    ] {
        let project = Server::start(vec![response("200 OK", PROJECT)]);
        let endpoint = Server::start(vec![
            response("200 OK", ENDPOINT_REGIONS),
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/endpoint_quote_zones.json"),
            ),
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/endpoint_quote_categories.json"),
            ),
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/endpoint_quote_services.json"),
            ),
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/endpoint_quote_packages.json"),
            ),
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/endpoint_quote_vpcs.json"),
            ),
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/endpoint_quote_subnets.json"),
            ),
            response("200 OK", NO_NATS),
            response("200 OK", &quote_body),
            response(
                "201 Created",
                r#"{"success":true,"code":0,"data":{"uuid":"enp-00000000-0000-0000-0000-0000000000c1","name":"demo"}}"#,
            ),
            response("200 OK", ENDPOINT_ROW),
        ]);
        let options = with_write_loopback(
            Product::Vserver,
            rotating_options(10, late_bearer),
            &project,
        );
        let options = with_write_loopback(Product::Vnetwork, options, &endpoint);
        let client = Client::new(&Config::new(options).unwrap());
        let mut input =
            CreateEndpointInput::new("demo", PAID_VPC, "sub-00000000-0000-0000-0000-000000000003");
        input.max_price = 850000.0;
        let result = client
            .create_endpoint(&RequestContext::new().0, input)
            .await;
        assert_eq!(project.requests(), 1);
        if should_send {
            let output = result.unwrap();
            assert_eq!(output.endpoint_id, PAID_ENDPOINT);
            assert_eq!(endpoint.requests(), 11);
        } else {
            let failure = result.expect_err("order must refuse before sending");
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
            assert_eq!(endpoint.requests(), 9);
        }
    }
}

#[tokio::test]
async fn nat_order_rechecks_priced_quote_receipt_before_sending() {
    let quote_body = include_str!("../../../tests/fixtures/network/quote_create_nat.json")
        .replace("Success", QUOTE_ONLY_CREDENTIAL);
    for (late_bearer, should_send) in [
        ("712400.00", false),
        ("850000", false),
        (QUOTE_ONLY_CREDENTIAL, false),
        (CLEAN_LATE_CREDENTIAL, true),
    ] {
        let vnetwork = Server::start(vec![
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/nat_quote_whitelist.json"),
            ),
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/list_nat_zones.json"),
            ),
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/list_nat_packages.json"),
            ),
            response(
                "200 OK",
                &include_str!("../../../tests/fixtures/network/nat_quote_vpcs.json")
                    .replace("proj-1", PAID_PROJECT)
                    .replace("zone-1", PAID_ZONE)
                    .replace("az-1", "az-home"),
            ),
            response("200 OK", NO_NATS),
            response("200 OK", &quote_body),
            response("201 Created", r#"{"success":true,"code":0}"#),
            response(
                "200 OK",
                include_str!("../../../tests/fixtures/network/nat_write_inventory.json"),
            ),
        ]);
        let billing = Server::start(vec![
            response("200 OK", NAT_AUTO),
            response("200 OK", r#"{"code":200,"data":{"accountId":712400}}"#),
            response(
                "200 OK",
                r#"{"code":200,"data":{"successAll":true,"errorAutoRenewResources":[]}}"#,
            ),
            response("200 OK", NAT_MANUAL),
        ]);
        let options = with_write_loopback(
            Product::Vnetwork,
            rotating_options(6, late_bearer).with_project_id(PAID_PROJECT.into()),
            &vnetwork,
        );
        let config = Config::new(with_write_loopback(Product::Billing, options, &billing)).unwrap();
        let mut input =
            CreateNatInstanceInput::new("example", PAID_ZONE, "az-1", "package-1", "vpc-1");
        input.max_price = 850000.0;
        let result = Client::new(&config)
            .create_nat_instance(&RequestContext::new().0, input)
            .await;
        if should_send {
            let output = result.unwrap();
            assert_eq!(output.nat_instance.unwrap().uuid, "nat-1");
            assert_eq!(vnetwork.requests(), 8);
            assert_eq!(billing.requests(), 4);
        } else {
            let failure = result.expect_err("NAT order must refuse before sending");
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
            assert_eq!(vnetwork.requests(), 6);
            assert_eq!(billing.requests(), 0);
        }
    }
}
