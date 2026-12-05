use super::*;

#[tokio::test]
async fn query_identifiers_reject_underscores_before_network() {
    let server = Server::start(vec![response("{}"), response("{}")]);
    let client = client(&server, "han-1");
    let ctx = RequestContext::new().0;
    let zone = client
        .get_default_volume_type(
            &ctx,
            GetDefaultVolumeTypeInput {
                zone_id: "zone_1".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(zone.error().class(), ErrorClass::InvalidInput);
    let backend = client
        .list_snapshot_policies(
            &ctx,
            ListSnapshotPoliciesInput {
                backend_id: "backend_1".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(backend.error().class(), ErrorClass::InvalidInput);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn aggregate_snapshots_rejects_underscored_id() {
    let server = Server::start(vec![
        response(
            r#"{"listData":[{"uuid":"volume-1"}],"page":1,"pageSize":1,"totalPage":1,"totalItem":1}"#,
        ),
        response(
            r#"{"items":[{"id":"snapshot_1","volumeId":"volume-1"}],"page":1,"pageSize":1,"totalPages":1,"totalItems":1}"#,
        ),
    ]);
    let result = client(&server, "han-1")
        .list_all_snapshots(&RequestContext::new().0, ListAllSnapshotsInput)
        .await;
    assert!(result.is_err());
    assert_eq!(server.requests(), 2);
}
