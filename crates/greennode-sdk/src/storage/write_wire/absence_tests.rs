use super::*;
use crate::storage::key_writes::DELETE_KEY;
use crate::testing::{Product, Response, Server, with_product_loopback};
use crate::{Config, ConfigOptions, EndpointOverrides, Secret};

const REGIONS: &str = include_str!("../../../tests/fixtures/storage/list_regions.json");
const CREATED_KEY: &str = r#"{"success":true,"data":{"userKeyId":"key-1","accessKey":"toy-access","secretKey":"toy-issued-secret"}}"#;
const KEY_GONE: &str = r#"{"success":false,"code":114}"#;

fn reply(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.as_bytes().to_vec(),
    }
}

fn client(server: &Server) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-storage-token"))
        .with_endpoint_overrides(EndpointOverrides {
            storage: Some(server.origin.clone()),
            ..Default::default()
        });
    Client::new(&Config::new(with_product_loopback(Product::Storage, options, server)).unwrap())
}

#[tokio::test]
async fn a_missing_key_reply_without_a_receipt_slot_is_a_typed_refusal() {
    let server = Server::start(vec![reply("404 Not Found", KEY_GONE)]);
    let client = client(&server);
    crate::wire::product::exit::scope(async {
        let filler = Evidence::new();
        let mut kept = Vec::new();
        while let Some(receipt) = filler.retain_test_receipt("test.guard", b"{}") {
            kept.push(receipt);
        }
        let (ctx, _) = RequestContext::new();
        let target = Target {
            sources: &SourceSet::default(),
            region: "hcm-3",
            path: &["key-1"],
            query: &[],
        };
        let Err(failure) = DELETE_KEY
            .send(&client, &ctx, target, None, &mut Evidence::for_write())
            .await
        else {
            panic!("a missing key reply was accepted");
        };
        assert!(failure.error().receipt_detail::<KeyAlreadyGone>().is_err());
        assert!(failure.error().detail::<RefusedGuard>().is_some());
        drop(kept);
        drop(filler);
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn delete_s3_key_refuses_redirect() {
    let server = Server::start(vec![
        reply("200 OK", REGIONS),
        Response::Http {
            status: "302 Found".into(),
            headers: vec![
                ("Location".into(), "/other".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
        reply("200 OK", r#"{"success":true}"#),
    ]);
    let result = client(&server)
        .delete_s3_key(
            &RequestContext::new().0,
            crate::storage::DeleteS3KeyInput::new("project-1", "key-1"),
        )
        .await;
    assert_eq!(
        result.unwrap_err().error().api_error().unwrap().status(),
        Some(302)
    );
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn a_discarded_key_keeps_no_response_receipts() {
    for (status, body) in [
        ("404 Not Found", "{}"),
        ("500 Internal Server Error", KEY_GONE),
    ] {
        let server = Server::start(vec![
            reply("200 OK", REGIONS),
            reply("200 OK", CREATED_KEY),
            reply(status, body),
        ]);
        let (ctx, _) = RequestContext::new();
        let mut issued = client(&server)
            .create_s3_key(&ctx, crate::storage::CreateS3KeyInput::new("project-1"))
            .await
            .unwrap();
        assert!(!issued.discard_after_delivery_failure().await, "{status}");
        assert_eq!(server.requests(), 3);
    }
    let server = Server::start(vec![
        reply("200 OK", REGIONS),
        reply("200 OK", CREATED_KEY),
        Response::RawClose(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
    ]);
    let mut issued = client(&server)
        .create_s3_key(
            &RequestContext::new().0,
            crate::storage::CreateS3KeyInput::new("project-1"),
        )
        .await
        .unwrap();
    assert!(!issued.discard_after_delivery_failure().await);
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn a_missing_key_receipt_never_reaches_a_public_error() {
    let server = Server::start(vec![reply("404 Not Found", KEY_GONE)]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let target = Target {
        sources: &SourceSet::default(),
        region: "hcm-3",
        path: &["key-1"],
        query: &[],
    };
    let mut evidence = Evidence::for_write();
    let Err(failure) = DELETE_KEY
        .send(&client, &ctx, target, None, &mut evidence)
        .await
    else {
        panic!("a missing key reply was accepted");
    };
    let error = failure.into_parts().0;
    assert!(error.detail::<KeyAlreadyGone>().is_none());
    assert!(error.receipt_detail::<KeyAlreadyGone>().unwrap().is_some());
    let public = evidence.screen_public_error(error);
    assert!(public.receipt_detail::<KeyAlreadyGone>().unwrap().is_none());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn an_incomplete_key_evidence_redacts_every_display_value_after_creation() {
    let server = Server::start(vec![reply("200 OK", REGIONS), reply("200 OK", CREATED_KEY)]);
    let (ctx, _) = RequestContext::new();
    let mut issued = client(&server)
        .create_s3_key(&ctx, crate::storage::CreateS3KeyInput::new("project-1"))
        .await
        .unwrap();
    assert_eq!(issued.redact_reflections("plain display"), "plain display");
    issued.evidence.mark_incomplete();
    assert_eq!(issued.redact_reflections("plain display"), "<redacted>");
    assert_eq!(server.requests(), 2);
}
