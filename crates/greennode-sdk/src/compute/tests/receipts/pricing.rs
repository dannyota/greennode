use serde_json::{Value, json};

use super::*;
use crate::wire::product::operation::RefusedGuard;

const LATER_BEARER: &str = "later-receipt-bearer";
const ZONES: &str = r#"{"data":[{"uuid":"zone-1","isEnabled":true}]}"#;

fn flavor() -> Value {
    let rows: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/compute/price-flavors.json"
    ))
    .unwrap();
    rows.into_iter().next().unwrap()
}

fn console() -> Vec<Response> {
    vec![
        response(ZONES),
        price_fixture("platforms"),
        price_fixture("families"),
    ]
}

fn catalogue() -> [Response; 4] {
    [
        price_fixture("disk-groups"),
        price_fixture("disks"),
        price_fixture("images"),
        price_fixture("quote"),
    ]
}

fn price_input() -> ListFlavorPricesInput {
    ListFlavorPricesInput {
        root_disk_type_id: "disk-1".into(),
        ..Default::default()
    }
}

async fn flavor_lookup_rechecks_eligible_rows(rotates_at: usize) {
    for dirty in [false, true] {
        let mut row = flavor();
        if dirty {
            row["unused"] = json!(LATER_BEARER);
        }
        let mut replies = console();
        replies.push(response(&json!([row]).to_string()));
        replies.extend(catalogue());
        let server = TestServer::start(replies);
        let (ctx, _) = RequestContext::new();
        let result = receipt_client(&server, rotates_at)
            .list_flavor_prices(&ctx, price_input())
            .await;
        assert_eq!(server.requests(), if dirty { rotates_at } else { 8 });
        if dirty {
            assert!(
                result
                    .unwrap_err()
                    .error()
                    .detail::<RefusedGuard>()
                    .is_some()
            );
        } else {
            assert_eq!(result.unwrap().items[0].price.monthly_price, Some(20.0));
        }
    }
}

#[tokio::test]
async fn flavor_disk_lookup_rechecks_eligible_rows() {
    flavor_lookup_rechecks_eligible_rows(4).await;
}

#[tokio::test]
async fn flavor_image_lookup_rechecks_eligible_rows() {
    flavor_lookup_rechecks_eligible_rows(6).await;
}

#[tokio::test]
async fn explicit_disk_lookup_rechecks_the_zone_without_matching_flavors() {
    for dirty in [false, true] {
        let mut zones: Value = serde_json::from_str(ZONES).unwrap();
        if dirty {
            zones["data"][0]["unused"] = json!(LATER_BEARER);
        }
        let server = TestServer::start(vec![
            response(&zones.to_string()),
            price_fixture("platforms"),
            price_fixture("families"),
            price_fixture("flavors"),
            price_fixture("disk-groups"),
            price_fixture("disks"),
        ]);
        let (ctx, _) = RequestContext::new();
        let result = receipt_client(&server, 4)
            .list_flavor_prices(
                &ctx,
                ListFlavorPricesInput {
                    zone_id: "zone-1".into(),
                    name: "unmatched".into(),
                    ..price_input()
                },
            )
            .await;
        let heads = server.heads();
        assert_eq!(heads.len(), if dirty { 4 } else { 6 });
        assert!(heads[3].starts_with(
            b"GET /v1/project-1/flavors/families/general/platforms/cpu?zoneId=zone-1 "
        ));
        if dirty {
            assert!(
                result
                    .unwrap_err()
                    .error()
                    .detail::<RefusedGuard>()
                    .is_some()
            );
        } else {
            assert!(heads[4].starts_with(b"GET /v1/project-1/volume_type_zones "));
            assert!(heads[5].starts_with(b"GET /v1/project-1/pool-1/volume_types "));
            let output = result.unwrap();
            assert!(output.items.is_empty());
            assert_eq!(output.metadata.requests, 6);
        }
    }
}

#[tokio::test]
async fn non_public_flavor_groups_recheck_the_explicit_zone_selection() {
    for dirty in [false, true] {
        let mut zones: Value = serde_json::from_str(ZONES).unwrap();
        if dirty {
            zones["data"][0]["unused"] = json!(LATER_BEARER);
        }
        let server = TestServer::start(vec![
            response(&zones.to_string()),
            price_fixture("platforms"),
            price_fixture("families"),
            response("[]"),
            response(r#"{"flavorZones":[]}"#),
            response("[]"),
            response("[]"),
        ]);
        let (ctx, _) = RequestContext::new();
        let result = receipt_client(&server, 4)
            .list_flavor_prices(
                &ctx,
                ListFlavorPricesInput {
                    zone_id: "zone-1".into(),
                    include_non_public: true,
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(server.requests(), if dirty { 4 } else { 7 });
        if dirty {
            assert!(
                result
                    .unwrap_err()
                    .error()
                    .detail::<RefusedGuard>()
                    .is_some()
            );
        } else {
            assert!(server.heads()[4].starts_with(b"GET /v1/project-1/flavor_zones/product "));
            assert_eq!(result.unwrap().metadata.excluded_groups, Some(0));
        }
    }
}

#[tokio::test]
async fn conflicting_flavor_batch_does_not_consume_row_budget() {
    let first = flavor();
    let mut conflict = first.clone();
    conflict["cpu"] = json!(3);
    let mut last = first.clone();
    last["flavorId"] = json!("flavor-last");
    let full_page = serde_json::to_string(&vec![&first; 9992]).unwrap();
    let server = TestServer::start(vec![
        price_fixture("zones"),
        price_fixture("platforms"),
        response(
            r#"[
            {"key":"general","value":"General","condition":{"codes":["cpu"]}},
            {"key":"conflicting","value":"Conflicting","condition":{"codes":["cpu"]}},
            {"key":"last","value":"Last","condition":{"codes":["cpu"]}}
        ]"#,
        ),
        response(&full_page),
        response(&json!([conflict, &first, &first]).to_string()),
        response(&json!([last]).to_string()),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = receipt_client(&server, usize::MAX)
        .list_flavor_prices(
            &ctx,
            ListFlavorPricesInput {
                allow_partial: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(!failure.error().has_class(ErrorClass::EstimateLimit));
    assert_eq!(server.requests(), 6);
    let partial = failure.partial().unwrap();
    assert_eq!(partial.metadata.failures.len(), 1);
    assert_eq!(partial.metadata.failures[0].code, "InvalidResponse");
    assert_eq!(
        partial
            .items
            .iter()
            .map(|row| row.flavor.flavor_id.as_str())
            .collect::<Vec<_>>(),
        ["flavor-1", "flavor-last"]
    );
}

#[tokio::test]
async fn grouped_reference_quote_rechecks_non_public_group_and_flavor() {
    let mut requests = Vec::new();
    let mut quotes = Vec::new();
    let mut refusals = Vec::new();
    for dirty in [None, Some("group"), Some("legacy flavor")] {
        let mut group = json!({"id":"group-1","zoneId":"zone-1"});
        let mut legacy = flavor();
        legacy["flavorZoneId"] = json!("group-1");
        match dirty {
            Some("group") => group["unused"] = json!(LATER_BEARER),
            Some("legacy flavor") => legacy["unused"] = json!(LATER_BEARER),
            _ => {}
        }
        let mut replies = console();
        replies.extend([
            price_fixture("flavors"),
            response(&json!({"flavorZones":[group]}).to_string()),
            response("[]"),
            response("[]"),
            response(&json!({"flavors":[legacy]}).to_string()),
        ]);
        replies.extend(catalogue());
        let server = TestServer::start(replies);
        let (ctx, _) = RequestContext::new();
        let result = receipt_client(&server, 11)
            .list_flavor_prices(
                &ctx,
                ListFlavorPricesInput {
                    include_non_public: true,
                    ..price_input()
                },
            )
            .await;
        let heads = server.heads();
        assert!(heads[7].starts_with(b"GET /v1/project-1/group-1/flavors "));
        requests.push(heads.len());
        quotes.push(
            heads
                .iter()
                .filter(|head| head.starts_with(b"POST /portal/v1/price "))
                .count(),
        );
        if dirty.is_some() {
            refusals.push(
                result.is_err_and(|failure| failure.error().detail::<RefusedGuard>().is_some()),
            );
        } else {
            let rows = result.unwrap().items;
            assert_eq!(
                rows.iter()
                    .map(|row| row.visibility.as_str())
                    .collect::<Vec<_>>(),
                ["unclassified", "console-family"]
            );
            assert!(rows.iter().all(|row| row.price.monthly_price == Some(20.0)));
        }
    }
    assert_eq!(quotes, [1, 0, 0]);
    assert_eq!(requests, [12, 11, 11]);
    assert_eq!(refusals, [true, true]);
}
