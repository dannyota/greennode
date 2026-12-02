use super::*;

#[tokio::test]
async fn zone_lookup_rechecks_engine_eligibility() {
    assert_eq!(
        recheck_create_catalogue_parent(0, 1).await,
        (1, Some(WriteDispatch::NotSent)),
    );
}

#[tokio::test]
async fn flavor_lookup_rechecks_each_catalogue_parent() {
    let engine = recheck_create_catalogue_parent(0, 2).await;
    let zones = recheck_create_catalogue_parent(1, 2).await;
    assert_eq!([engine, zones], [(2, Some(WriteDispatch::NotSent)); 2]);
}

#[tokio::test]
async fn create_rechecks_each_downstream_catalogue_parent() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for requests in 3..=5 {
        for dirty in 0..requests {
            actual.push((
                dirty,
                requests,
                recheck_create_catalogue_parent(dirty, requests).await,
            ));
            expected.push((dirty, requests, (requests, Some(WriteDispatch::NotSent))));
        }
    }
    assert_eq!(actual, expected);
}

async fn recheck_create_catalogue_parent(
    dirty: usize,
    requests: usize,
) -> (usize, Option<WriteDispatch>) {
    const LATER: &str = "late-database-catalogue-bearer";
    let mut replies = catalogs();
    let Response::Http { body, .. } = &replies[dirty] else {
        unreachable!()
    };
    let mut catalog: serde_json::Value = serde_json::from_slice(body).unwrap();
    catalog["unused"] = serde_json::json!(LATER);
    replies[dirty] = response("200 OK", catalog.to_string().as_bytes());
    replies.push(response(
        "200 OK",
        br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#,
    ));
    replies.push(response("200 OK", DETAIL));
    let server = Server::start(replies);
    let client = Client::new(
        &Config::new(with_write_loopback(
            Product::Database,
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_project_id("project-1".into())
                .with_credentials_provider(Arc::new(Rotating(0.into(), requests, LATER))),
            &server,
        ))
        .unwrap(),
    );
    let (ctx, _) = RequestContext::new();
    let result = crate::testing::flow_check_scope(
        "database create late catalogue parent",
        &[],
        None,
        client.create_database_instance(&ctx, create_input()),
    )
    .await;
    let dispatch = result.err().map(|failure| {
        assert!(failure.partial().is_none());
        failure.write_dispatch()
    });
    (server.requests(), dispatch)
}
