use super::*;
use crate::testing::{Product, Response, Server, with_product_loopback};
use crate::{Config, ConfigOptions, EndpointOverrides, Secret};

const ABSENT: &str = include_str!("../../../tests/fixtures/storage/error_envelope_not_found.json");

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

fn target<'a>(project: &'a str, bucket: &'a str, sources: &'a SourceSet) -> BucketTarget<'a> {
    BucketTarget {
        region: "hcm-3",
        sources,
        project,
        bucket,
    }
}

#[tokio::test]
async fn a_bucket_absence_decides_only_its_exact_bucket() {
    let server = Server::start(vec![Response::Http {
        status: "200 OK".into(),
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Length".into(), ABSENT.len().to_string()),
        ],
        body: ABSENT.as_bytes().to_vec(),
    }]);
    let client = client(&server);
    crate::wire::product::exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = client.bucket_evidence();
        let sources = SourceSet::default();
        let read = target("project-1", "bucket-a", &sources);
        let error = client
            .read_bucket_source(&ctx, &read, &mut evidence)
            .await
            .err()
            .unwrap();
        for other in [
            target("project-1", "bucket-b", &sources),
            target("project-2", "bucket-a", &sources),
        ] {
            assert!(bucket_absence(&error, &other).unwrap().is_none());
        }
        assert!(
            decide_with_sources(
                &evidence,
                &bucket_absence(&error, &read).unwrap().unwrap(),
                |_| ()
            )
            .is_ok()
        );
        let public = evidence.screen_public_error(*error);
        assert!(public.receipt_detail::<BucketAbsent>().unwrap().is_none());
    })
    .await;
    assert_eq!(server.requests(), 1);
}
