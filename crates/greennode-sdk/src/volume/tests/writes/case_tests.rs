use super::*;

#[tokio::test]
async fn detach_recognizes_go_folded_stopped_server() {
    let server = Server::start(vec![
        response(IN_USE),
        response(r#"{"data":{"status":"ſtopped","bootVolumeId":"boot-1"}}"#),
        reply(ACCEPTED, ""),
    ]);
    let output = client(&server, "hcm-3")
        .detach_volume(
            &RequestContext::new().0,
            DetachVolumeInput {
                volume_id: "volume-1".into(),
                server_id: "server-1".into(),
                allow_running: false,
                no_wait: true,
            },
        )
        .await;
    assert!(output.is_ok());
    assert_eq!(server.requests(), 3);
}
