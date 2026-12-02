use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde_json::{Value, json};

use super::*;
use crate::{CredentialsProvider, Token};

const LATE: &str = "synthetic-late-volume-bearer";
const ORDINARY: &str = "unused-fixture-field";
const ZONE_TARGET: &str = "/server/v1/project-1/volume_type_zones";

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
                TOKEN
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
    configured_client(
        server,
        "hcm-3",
        ConfigOptions::default()
            .with_clock(crate::testing::retry_clock())
            .with_credentials_provider(Arc::new(Rotating {
                attempts: AtomicUsize::new(0),
                after,
            })),
    )
}

async fn flow<T>(name: &'static str, operation: impl Future<Output = T>) -> T {
    crate::wire::product::exit::flow::fixture_scope(name, &[], None, operation).await
}

fn reply(body: Value) -> Response {
    response(&body.to_string())
}

fn assert_targets(server: &Server, targets: &[&str]) {
    assert_eq!(server.requests(), targets.len());
    for (head, target) in server.heads().iter().zip(targets) {
        let actual = head.split(|byte| *byte == b' ').nth(1);
        assert_eq!(actual, Some(target.as_bytes()));
    }
}

fn assert_refused<T>(result: Result<T, Failure<T>>) {
    let Err(failure) = result else {
        panic!("expected a source refusal");
    };
    assert!(failure.partial().is_none());
    let error = failure.error();
    assert!(error.has_identity(crate::ErrorClass::InvalidInput));
    assert!(!format!("{error:?}").contains(LATE));
}

#[tokio::test]
async fn volume_type_fanout_rechecks_zone_source() {
    let targets = [
        "/server/v1/project-1/volume_type_zones?zoneId=zone-fixture",
        "/server/v1/project-1/parent-type/volume_types",
    ];
    for extra in [ORDINARY, LATE] {
        let server = Server::start(vec![
            reply(json!({"volumeTypeZones":[
                {"id":"parent-type","zone":{"uuid":"zone-fixture"},"ignored":extra},
                {"id":"other-parent","zone":{"uuid":"other-zone"}}
            ]})),
            response(r#"{"VolumeTypes":[{"id":"disk-type"}]}"#),
        ]);
        let (ctx, _) = RequestContext::new();
        let client = rotating(&server, 1);
        let result = flow(
            "volume_type_fanout_rechecks_zone_source",
            client.list_volume_types(
                &ctx,
                ListVolumeTypesInput {
                    zone_id: "zone-fixture".into(),
                    ..Default::default()
                },
            ),
        )
        .await;
        if extra == LATE {
            assert_targets(&server, &targets[..1]);
            assert_refused(result);
        } else {
            assert_targets(&server, &targets);
            let output = result.unwrap();
            assert_eq!(output.items.len(), 1);
            assert_eq!(output.items[0].id, "disk-type");
            assert_eq!(output.items[0].volume_type_zone_id, "parent-type");
        }
    }
}

fn volume_page(page: usize, extra: &str) -> Response {
    reply(json!({
        "listData":[{"uuid":format!("volume-{page}"),"ignored":extra}],
        "page":page,"pageSize":1,"totalPage":3,"totalItem":3
    }))
}

fn snapshot_page(volume: usize, page: usize, total: usize, extra: &str) -> Response {
    reply(json!({
        "items":[{"id":format!("snapshot-{volume}-{page}"),"volumeId":format!("volume-{volume}"),"ignored":extra}],
        "page":page,"pageSize":1,"totalPages":total,"totalItems":total
    }))
}

#[tokio::test]
async fn snapshot_fanout_rechecks_producing_volume_page() {
    let targets = [
        "/server/v2/project-1/volumes?name=&page=1&size=10000",
        "/server/v2/project-1/volumes?name=&page=2&size=10000",
        "/server/v2/project-1/volumes?name=&page=3&size=10000",
        "/server/v2/project-1/volumes/volume-1/snapshots?page=1&size=10000",
        "/server/v2/project-1/volumes/volume-1/snapshots?page=2&size=10000",
        "/server/v2/project-1/volumes/volume-1/snapshots?page=3&size=10000",
        "/server/v2/project-1/volumes/volume-2/snapshots?page=1&size=10000",
        "/server/v2/project-1/volumes/volume-3/snapshots?page=1&size=10000",
    ];
    for (tainted, rotate_after, sent) in [
        (0, 1, 8),
        (1, 2, 2),
        (1, 3, 3),
        (2, 6, 6),
        (4, 5, 5),
        (4, 6, 8),
    ] {
        let extra = |reply| if reply == tainted { LATE } else { ORDINARY };
        let server = Server::start(vec![
            volume_page(1, extra(1)),
            volume_page(2, extra(2)),
            volume_page(3, extra(3)),
            snapshot_page(1, 1, 3, extra(4)),
            snapshot_page(1, 2, 3, extra(5)),
            snapshot_page(1, 3, 3, extra(6)),
            snapshot_page(2, 1, 1, extra(7)),
            snapshot_page(3, 1, 1, extra(8)),
        ]);
        let (ctx, _) = RequestContext::new();
        let client = rotating(&server, rotate_after);
        let result = flow(
            "snapshot_fanout_rechecks_producing_volume_page",
            client.list_all_snapshots(&ctx, ListAllSnapshotsInput),
        )
        .await;
        assert_targets(&server, &targets[..sent]);
        if sent == targets.len() {
            let output = result.unwrap();
            let ids: Vec<_> = output.items.iter().map(|row| row.id.as_str()).collect();
            assert_eq!(
                ids,
                [
                    "snapshot-1-1",
                    "snapshot-1-2",
                    "snapshot-1-3",
                    "snapshot-2-1",
                    "snapshot-3-1"
                ]
            );
        } else {
            assert_refused(result);
        }
    }
}

#[tokio::test]
async fn resize_quote_rechecks_volume_source() {
    let targets = ["/server/v2/project-1/volumes/volume-1", "/portal/v1/price"];
    for extra in [ORDINARY, LATE] {
        let server = Server::start(vec![
            reply(
                json!({"data":{"uuid":"volume-1","status":"AVAILABLE","size":15,
                "volumeTypeId":"resize-disk","ignored":extra}}),
            ),
            response(r#"{"optimumPrice":12}"#),
        ]);
        let (ctx, _) = RequestContext::new();
        let client = rotating(&server, 1);
        let result = flow(
            "resize_quote_rechecks_volume_source",
            client.quote_resize_volume(
                &ctx,
                ResizeVolumeInput {
                    volume_id: "volume-1".into(),
                    size: 42,
                    ..Default::default()
                },
            ),
        )
        .await;
        if extra == LATE {
            assert_targets(&server, &targets[..1]);
            assert_refused(result);
        } else {
            assert_targets(&server, &targets);
            assert_eq!(result.unwrap().optimum_price, 12.0);
            let expected = json!({"resourceType":"volume","action":"resize","resourceInfo":{
                "newSize":42,"newVolumeTypeId":"resize-disk","volumeId":"volume-1"
            }});
            assert!(serde_json::from_slice::<Value>(&server.bodies()[1]).unwrap() == expected);
        }
    }
}

#[tokio::test]
async fn volume_prices_recheck_selected_catalogues() {
    let targets = [
        "/server/v1/project-1/zones",
        ZONE_TARGET,
        "/server/v1/project-1/volumes/encryption_types",
        "/server/v1/project-1/parent-price/volume_types",
        "/server/v1/project-1/other-parent/volume_types",
        "/portal/v1/price",
    ];
    for (tainted, rotate_after, sent, encryption) in [
        (0, 3, 6, "aes_1"),
        (1, 3, 5, "aes_1"),
        (2, 3, 3, "aes_1"),
        (2, 5, 5, "aes_1"),
        (3, 3, 5, "aes_1"),
        (3, 3, 6, "none"),
        (4, 4, 5, "aes_1"),
        (5, 5, 5, "aes_1"),
    ] {
        let extra = |reply| if reply == tainted { LATE } else { ORDINARY };
        let server = Server::start(vec![
            reply(
                json!({"data":[{"uuid":"price-zone","name":"Price zone","isEnabled":true,"ignored":extra(1)}]}),
            ),
            reply(
                json!({"volumeTypeZones":[{"id":"parent-price","ignored":extra(2)},{"id":"other-parent"}]}),
            ),
            reply(json!([{"key":"aes_1","ignored":extra(3)}])),
            reply(
                json!({"volumeTypes":[{"id":"price-disk","name":"SSD","minSize":7,"maxSize":20,"ignored":extra(4)}]}),
            ),
            reply(
                json!({"volumeTypes":[{"id":"price-disk","name":"SSD","minSize":7,"maxSize":20,"ignored":extra(5)}]}),
            ),
            response(r#"{"optimumPrice":70}"#),
        ]);
        let (ctx, _) = RequestContext::new();
        let client = rotating(&server, rotate_after);
        let result = flow(
            "volume_prices_recheck_selected_catalogues",
            client.list_volume_prices(
                &ctx,
                ListVolumePricesInput {
                    encryption: encryption.into(),
                    ..Default::default()
                },
            ),
        )
        .await;
        assert_targets(&server, &targets[..sent]);
        if sent == targets.len() {
            let output = result.unwrap();
            assert_eq!(output.items.len(), 2);
            for item in &output.items {
                assert_eq!(item.size_gb, 7);
                assert_eq!(item.price_per_gb, Some(10.0));
            }
            let mut expected = json!({"resourceType":"volume","action":"create","resourceInfo":{
                "zoneId":"price-zone","volumeTypeId":"price-disk","size":7,"period":1,"isPoc":false
            }});
            if encryption != "none" {
                expected["resourceInfo"]["encryptionType"] = json!("aes_1");
            }
            assert!(serde_json::from_slice::<Value>(&server.bodies()[5]).unwrap() == expected);
        } else {
            assert_refused(result);
        }
    }
}

#[tokio::test]
async fn standalone_volume_lists_keep_compatible_fields() {
    let server = Server::start(vec![
        response(r#"{"VolumeTypeZones":[{"ID":"parent-type","Zone":{"UUID":"zone-fixture"}}]}"#),
        response(r#"{"VolumeTypes":[{"ID":"disk-type"}]}"#),
        response(
            r#"{"ListData":[{"UUID":"volume-1"}],"Page":1,"PageSize":1,"TotalPage":1,"TotalItem":1}"#,
        ),
        response(
            r#"{"Items":[{"ID":"snapshot-1","VolumeId":"volume-1"}],"Page":1,"PageSize":1,"TotalPages":1,"TotalItems":1}"#,
        ),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server, "hcm-3");
    let zones = client
        .list_volume_type_zones(&ctx, ListVolumeTypeZonesInput::default())
        .await
        .unwrap();
    assert_eq!(zones.items[0].id, "parent-type");
    assert_eq!(zones.items[0].zone.uuid, "zone-fixture");
    let types = client
        .list_volume_types(
            &ctx,
            ListVolumeTypesInput {
                volume_type_zone_id: "parent-type".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(types.items[0].id, "disk-type");
    let volumes = client
        .list_volumes(&ctx, ListVolumesInput::default())
        .await
        .unwrap();
    assert_eq!(volumes.items[0].uuid, "volume-1");
    let snapshots = client
        .list_snapshots(
            &ctx,
            ListSnapshotsInput {
                volume_id: "volume-1".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(snapshots.items[0].id, "snapshot-1");
    assert_targets(
        &server,
        &[
            ZONE_TARGET,
            "/server/v1/project-1/parent-type/volume_types",
            "/server/v2/project-1/volumes?name=&page=1&size=10000",
            "/server/v2/project-1/volumes/volume-1/snapshots?page=1&size=10000",
        ],
    );
}

#[tokio::test]
async fn inventory_refuses_encoded_reflections() {
    let body = VOLUMES.replace("<name>", "synthetic%2dvolume%2dbearer");
    let server = Server::start(vec![response(&body)]);
    let (ctx, _) = RequestContext::new();
    let error = client(&server, "hcm-3")
        .list_volumes(&ctx, ListVolumesInput::default())
        .await
        .unwrap_err();
    assert!(error.partial().is_none());
    assert!(!format!("{error:?}").contains(TOKEN));
}

#[tokio::test]
async fn volume_price_discovery_rechecks_explicit_zone_before_each_lookup() {
    let targets = [
        "/server/v1/project-1/zones",
        ZONE_TARGET,
        "/server/v1/project-1/volumes/encryption_types",
        "/server/v1/project-1/parent-price/volume_types",
        "/portal/v1/price",
    ];
    let mut observed = Vec::new();
    for (extra, rotate_after) in [(ORDINARY, 1), (LATE, 1), (LATE, 2), (LATE, 3)] {
        let server = Server::start(vec![
            reply(json!({"data":[{"uuid":"price-zone","isEnabled":true,"ignored":extra}]})),
            response(r#"{"volumeTypeZones":[{"id":"parent-price"}]}"#),
            response("[]"),
            response(
                r#"{"volumeTypes":[{"id":"price-disk","name":"SSD","minSize":7,"maxSize":20}]}"#,
            ),
            response(r#"{"optimumPrice":70}"#),
        ]);
        let (ctx, _) = RequestContext::new();
        let client = rotating(&server, rotate_after);
        let result = flow(
            "volume_price_discovery_rechecks_explicit_zone_before_each_lookup",
            client.list_volume_prices(
                &ctx,
                ListVolumePricesInput {
                    zone_id: "price-zone".into(),
                    encryption: "none".into(),
                    ..Default::default()
                },
            ),
        )
        .await;
        let count = server.requests();
        assert_targets(&server, &targets[..count]);
        if extra == LATE {
            assert_refused(result);
        } else {
            assert_eq!(result.unwrap().items.len(), 1);
        }
        observed.push(count);
    }
    assert_eq!(observed, [5, 1, 2, 3]);
}

#[tokio::test]
async fn volume_type_fanout_accepts_null_zone_list() {
    let server = Server::start(vec![response("null")]);
    let client = client(&server, "hcm-3");
    let (ctx, _) = RequestContext::new();
    let result = flow(
        "volume_type_fanout_accepts_null_zone_list",
        client.list_volume_types(
            &ctx,
            ListVolumeTypesInput {
                zone_id: "zone-fixture".into(),
                ..Default::default()
            },
        ),
    )
    .await;
    assert_targets(
        &server,
        &["/server/v1/project-1/volume_type_zones?zoneId=zone-fixture"],
    );
    assert!(result.unwrap().items.is_empty());
}

#[tokio::test]
async fn unencrypted_volume_prices_release_unused_catalogue_receipt() {
    const TYPE_CATALOGUES: usize = 998;
    let parents: Vec<_> = (0..TYPE_CATALOGUES)
        .map(|index| json!({"id":format!("parent-{index}")}))
        .collect();
    let server = Server::start(
        [
            response(r#"{"data":[{"uuid":"price-zone","isEnabled":true}]}"#),
            reply(json!({"volumeTypeZones":parents})),
            response(r#"[{"key":"aes_1"}]"#),
        ]
        .into_iter()
        .chain((0..TYPE_CATALOGUES).map(|_| {
            response(
                r#"{"volumeTypes":[{"id":"price-disk","name":"SSD","minSize":7,"maxSize":20}]}"#,
            )
        }))
        .chain([response(r#"{"optimumPrice":70}"#)])
        .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let client = client_with_options(
        &server,
        "hcm-3",
        ConfigOptions::default().with_clock(crate::testing::retry_clock()),
    );
    let result = flow(
        "unencrypted_volume_prices_release_unused_catalogue_receipt",
        client.list_volume_prices(
            &ctx,
            ListVolumePricesInput {
                encryption: "none".into(),
                max_requests: 1100,
                ..Default::default()
            },
        ),
    )
    .await;
    assert_eq!(server.requests(), TYPE_CATALOGUES + 4);
    let out = result.unwrap();
    assert_eq!(out.items.len(), TYPE_CATALOGUES);
    assert!(
        out.items
            .iter()
            .all(|row| row.price.monthly_price == Some(70.0))
    );
    assert!(
        server
            .heads()
            .last()
            .unwrap()
            .starts_with(b"POST /portal/v1/price ")
    );
}
