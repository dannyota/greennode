use super::{Arc, BearerSource, Dir, RequestContext, server, source};

#[tokio::test]
async fn fixture_does_not_share_production_disk_cache() {
    let dir = Dir::new();
    let server = server(3);
    let clock = Arc::new(crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH));
    let (ctx, _) = RequestContext::new();
    let production = source(&server, clock.clone(), Some(dir.0.join("cache")));
    assert!(production.token(&ctx).await.is_ok());
    let mut fixture = source(&server, clock.clone(), Some(dir.0.join("cache")));
    fixture.endpoint = None;
    fixture
        .set_test_fixture(crate::testing::ServiceAccountFixture {
            origin: server.origin.clone(),
            trust: crate::wire::connection::FixtureTrust::new(&server),
        })
        .unwrap();
    assert!(fixture.token(&ctx).await.is_ok());
    assert_eq!(server.requests(), 2);

    let mut fixture_first = source(&server, clock.clone(), Some(dir.0.join("other")));
    fixture_first.endpoint = None;
    fixture_first
        .set_test_fixture(crate::testing::ServiceAccountFixture {
            origin: server.origin.clone(),
            trust: crate::wire::connection::FixtureTrust::new(&server),
        })
        .unwrap();
    assert!(fixture_first.token(&ctx).await.is_ok());
    assert!(!dir.0.join("other").exists());
}
