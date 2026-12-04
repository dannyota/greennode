use super::*;

#[tokio::test]
async fn volume_detail_ignores_dropped_fields_in_flow_check() {
    let mut first: serde_json::Value = serde_json::from_str(VOLUME).unwrap();
    first["data"]["name"] = serde_json::json!("derived-volume");
    first["ignored"] = serde_json::json!("independent-volume");
    let second = VOLUME.replace("volume-1", "independent-volume");
    let server = Server::start(vec![
        response(&first.to_string()),
        response(&second),
        response(VOLUME),
    ]);
    let client = client(&server, "han-1");
    let ctx = RequestContext::new().0;
    let (independent, known) = crate::testing::flow_check_scope(
        "volume detail projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .get_volume(
                    &ctx,
                    GetVolumeInput {
                        volume_id: "volume-1".into(),
                    },
                )
                .await
                .unwrap();
            let independent = client
                .get_volume(
                    &ctx,
                    GetVolumeInput {
                        volume_id: "independent-volume".into(),
                    },
                )
                .await;
            let known = client
                .get_volume(
                    &ctx,
                    GetVolumeInput {
                        volume_id: "derived-volume".into(),
                    },
                )
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}
