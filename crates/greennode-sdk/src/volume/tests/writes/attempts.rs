use super::*;

#[tokio::test]
async fn volume_write_attempt_rechecks_volume_and_detachment_proofs() {
    let ctx = RequestContext::new().0;
    let attached = r#"{"data":{"uuid":"volume-1","status":"IN-USE","serverId":"server-1","serverIdList":["server-1"]}}"#;
    for (action, reflects) in [
        ("delete", false),
        ("delete", true),
        ("attach", true),
        ("detach", true),
    ] {
        let note = if reflects {
            "toy-last-bearer"
        } else {
            "ordinary-note"
        };
        let mut volume: serde_json::Value = serde_json::from_str(if action == "detach" {
            attached
        } else {
            AVAILABLE
        })
        .unwrap();
        let mut server_detail =
            serde_json::json!({"data":{"status":"STOPPED","bootVolumeId":"boot-1"}});
        if action == "detach" {
            server_detail["data"]["note"] = note.into();
        } else {
            volume["data"]["note"] = note.into();
        }
        let mut replies = vec![response(&volume.to_string())];
        if action == "detach" {
            replies.push(response(&server_detail.to_string()));
        }
        replies.push(reply(ACCEPTED, ""));
        let server = if action == "delete" {
            delete_fixture::server(replies, "hcm-3")
        } else {
            Server::start(replies)
        };
        let tokens: &'static [&'static str] = if action == "delete" && !reflects {
            &["toy-read-bearer"; 6]
        } else if action == "delete" {
            &["toy-read-bearer"; 3]
        } else if action == "detach" {
            &["toy-read-bearer", "toy-server-bearer"]
        } else {
            &["toy-read-bearer"]
        };
        let client = changing_client_mode(&server, tokens, action == "delete");
        let result = match action {
            "delete" => client
                .delete_volume(
                    &ctx,
                    DeleteVolumeInput {
                        volume_id: "volume-1".into(),
                        no_wait: true,
                    },
                )
                .await
                .map(|_| ())
                .map_err(|error| error.write_dispatch()),
            "attach" => client
                .attach_volume(
                    &ctx,
                    AttachVolumeInput {
                        volume_id: "volume-1".into(),
                        server_id: "server-1".into(),
                        no_wait: true,
                    },
                )
                .await
                .map(|_| ())
                .map_err(|error| error.write_dispatch()),
            _ => client
                .detach_volume(
                    &ctx,
                    DetachVolumeInput {
                        volume_id: "volume-1".into(),
                        server_id: "server-1".into(),
                        no_wait: true,
                        allow_running: false,
                    },
                )
                .await
                .map(|_| ())
                .map_err(|error| error.write_dispatch()),
        };
        assert_eq!(
            result,
            if reflects {
                Err(WriteDispatch::NotSent)
            } else {
                Ok(())
            },
            "{action}"
        );
        if action == "delete" {
            let mut expected = vec![
                ("GET", "/accounts-api/v1/auth/userinfo"),
                ("GET", "/server/v1/projects"),
                ("GET", "/server/v2/project-1/volumes/volume-1"),
            ];
            if !reflects {
                expected.extend([
                    ("GET", "/accounts-api/v1/auth/userinfo"),
                    ("GET", "/server/v1/projects"),
                    ("DELETE", "/server/v2/project-1/volumes/volume-1"),
                ]);
            }
            delete_fixture::assert_requests(&server, &expected);
        } else {
            assert_eq!(
                server.requests(),
                1 + usize::from(action == "detach") + usize::from(!reflects)
            );
        }
    }
}
