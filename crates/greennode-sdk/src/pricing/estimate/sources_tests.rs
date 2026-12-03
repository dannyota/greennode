use super::*;
use crate::pricing::{EstimateServer, EstimateStorage};
use crate::wire::test_server::{Response, Server};
use crate::{Config, ConfigOptions, CredentialsProvider, EndpointOverrides, Secret, Token};
use serde_json::json;
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicUsize, Ordering},
};

const LATER: &str = "estimate-late-credential";

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("../../../tests/fixtures/pricing/", $name, ".json"))
    };
}

struct Rotate(AtomicUsize, usize);

impl CredentialsProvider for Rotate {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        let rotating = self.0.fetch_add(1, Ordering::Relaxed) >= self.1;
        Box::pin(async move {
            Ok(Token::new(
                Secret::new(if rotating {
                    LATER
                } else {
                    "initial-estimate-token"
                }),
                None,
            ))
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

fn response(body: &str) -> Response {
    Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

async fn storage_estimate(taint_region: bool, taint_type: bool) {
    let mut regions =
        json!({"success":true,"datas":[{"regionId":"region-2","regionName":"DAD01"}]});
    if taint_region {
        regions["datas"][0]["unused"] = LATER.into();
    }
    let mut types: Value = serde_json::from_str(fixture!("discovery_project_types")).unwrap();
    if taint_type {
        types["datas"][0]["unused"] = LATER.into();
    }
    let regions = regions.to_string();
    let types = types.to_string();
    let bodies = [
        regions.as_str(),
        types.as_str(),
        fixture!("discovery_purchase_types"),
        fixture!("discovery_config_min_quota"),
        fixture!("discovery_config_max_quota"),
        fixture!("discovery_config_max_projects"),
        fixture!("discovery_config_iam_checkout"),
        fixture!("discovery_quote_gold"),
        fixture!("discovery_quote_gold"),
    ];
    let retained = bodies.iter().map(|body| body.trim().len()).sum();
    let server = Server::start(bodies.into_iter().map(response).collect());
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_clock(crate::testing::retry_clock())
            .with_credentials_provider(Arc::new(Rotate(0.into(), 8)))
            .with_endpoint_overrides(EndpointOverrides {
                storage: Some(server.origin.clone()),
                ..Default::default()
            }),
    )
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    config
        .session()
        .test_retained_byte_limit
        .set(retained)
        .unwrap();
    let mut first = EstimateStorage::new("first", "Gold", 1, 30);
    first.region = "DAD01".into();
    let mut second = EstimateStorage::new("second", "Gold", 1, 31);
    second.region = "region-2".into();
    let (ctx, _) = RequestContext::new();
    let client = Client::new(&config);
    let result = crate::testing::flow_check_scope(
        "estimate reuses the storage catalogue and region proofs",
        &[OP],
        None,
        client.estimate(
            &ctx,
            EstimateInput {
                storage: vec![first, second],
                allow_partial: true,
                ..Default::default()
            },
        ),
    )
    .await;
    let tainted = taint_region || taint_type;
    assert_eq!(
        server.requests(),
        if tainted { 8 } else { 9 },
        "estimate result: {result:?}"
    );
    if tainted {
        let failure = result.unwrap_err();
        let output = failure.partial().unwrap();
        assert_eq!(output.items[0].price.status, "quoted");
        assert_eq!(output.items[1].price.status, "failed");
    } else {
        assert!(
            result
                .unwrap()
                .items
                .iter()
                .all(|item| item.price.status == "quoted")
        );
    }
}

#[tokio::test]
async fn estimate_rechecks_storage_region_header_source_across_items() {
    storage_estimate(false, false).await;
    storage_estimate(true, false).await;
}

#[tokio::test]
async fn estimate_rechecks_cached_storage_type_source_across_items() {
    storage_estimate(false, true).await;
}

#[tokio::test]
async fn estimate_rechecks_selected_disks_before_encryption_and_image_lookups() {
    for encrypted in [false, true] {
        let mut types: Value = serde_json::from_str(fixture!("discovery_types")).unwrap();
        types["volumeTypes"][0]["trace"] = LATER.into();
        let server = Server::start(vec![
            response(r#"{"data":[{"uuid":"HCM03-1C","isEnabled":true}]}"#),
            response(fixture!("list_volume_type_zones")),
            response(&types.to_string()),
            response(if encrypted {
                fixture!("discovery_encryption_types")
            } else {
                fixture!("discovery_os_images")
            }),
        ]);
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_project_id("project-1".into())
                .with_clock(crate::testing::retry_clock())
                .with_credentials_provider(Arc::new(Rotate(0.into(), 3)))
                .with_endpoint_overrides(EndpointOverrides {
                    vserver: Some(server.origin.clone()),
                    portal: Some(server.origin.clone()),
                    ..Default::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let mut row = EstimateServer::new("web", "HCM03-1C", "flav-1", "img-5", 1, 20, "vtype-1");
        if encrypted {
            row.root_disk_encryption_type_id = "toy-encryption-b".into();
        }
        let (ctx, _) = RequestContext::new();
        let result = Client::new(&config)
            .estimate(
                &ctx,
                EstimateInput {
                    servers: vec![row],
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(server.requests(), 3, "encrypted={encrypted}");
        assert!(result.is_err());
    }
}
