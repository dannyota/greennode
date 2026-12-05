use super::*;

#[tokio::test]
async fn rounded_quote_is_rechecked_with_the_volume_order_bearer() {
    for (tokens, allowed) in [
        (&["toy-inventory", "toy-quote", "50.00"][..], false),
        (&["toy-inventory", "toy-quote", "50.01"][..], true),
    ] {
        let server = Server::start(vec![
            response(EMPTY),
            response(r#"{"optimumPrice":49.999}"#),
            reply(ACCEPTED, r#"{"data":{"uuid":"volume-1"}}"#),
        ]);
        let result = changing_client(&server, tokens)
            .create_volume(
                &RequestContext::new().0,
                CreateVolumeInput {
                    no_wait: true,
                    ..create()
                },
            )
            .await;
        assert_eq!(
            result.map(|_| ()).map_err(|error| error.write_dispatch()),
            if allowed {
                Ok(())
            } else {
                Err(WriteDispatch::NotSent)
            }
        );
        assert_eq!(server.requests(), if allowed { 3 } else { 2 });
    }
}

#[tokio::test]
async fn a_reflecting_volume_404_does_not_confirm_deletion() {
    for (body, allowed) in [
        (
            r#"{"message":"The volume volume-1 was not found in the requested project inventory"}"#,
            true,
        ),
        (
            r#"{"message":"The volume volume-1 was not found; synthetic-volume-bearer was reflected"}"#,
            false,
        ),
    ] {
        let server = delete_fixture::server(
            vec![
                response(AVAILABLE),
                reply(ACCEPTED, ""),
                reply("404 Not Found", body),
            ],
            "hcm-3",
        );
        let result = delete_fixture::client(&server, "hcm-3")
            .delete_volume(
                &RequestContext::new().0,
                DeleteVolumeInput {
                    volume_id: "volume-1".into(),
                    no_wait: false,
                },
            )
            .await;
        assert_eq!(result.is_ok(), allowed);
        delete_fixture::assert_requests(
            &server,
            &[
                ("GET", "/accounts-api/v1/auth/userinfo"),
                ("GET", "/server/v1/projects"),
                ("GET", "/server/v2/project-1/volumes/volume-1"),
                ("GET", "/accounts-api/v1/auth/userinfo"),
                ("GET", "/server/v1/projects"),
                ("DELETE", "/server/v2/project-1/volumes/volume-1"),
                ("GET", "/server/v2/project-1/volumes/volume-1"),
            ],
        );
    }
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Go encoding/json and RFC 9110 fixtures here use ASCII"
)]
async fn volume_mutation_guards_reject_lone_folded_operand_names() {
    for field in ["serverId", "status"] {
        let variant = AVAILABLE.replace(
            &format!("\"{field}\""),
            &format!("\"{}\"", field.to_uppercase()),
        );
        let server = delete_fixture::server(vec![response(&variant), reply(ACCEPTED, "")], "hcm-3");
        let result = delete_fixture::client(&server, "hcm-3")
            .delete_volume(
                &RequestContext::new().0,
                DeleteVolumeInput {
                    volume_id: "volume-1".into(),
                    no_wait: true,
                },
            )
            .await;
        let Err(error) = result else {
            panic!("accepted a folded {field} operand");
        };
        assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(
            error.error().api_error().map(crate::ApiError::code),
            Some("InvalidResponse")
        );
        delete_fixture::assert_requests(
            &server,
            &[
                ("GET", "/accounts-api/v1/auth/userinfo"),
                ("GET", "/server/v1/projects"),
                ("GET", "/server/v2/project-1/volumes/volume-1"),
            ],
        );
    }
}
#[tokio::test]
async fn attachment_receipt_rechecks_server_id_list_with_identifier_rules() {
    for (tokens, allowed) in [
        (&["toy-volume-read", "jkl"][..], false),
        (&["toy-volume-read", "mno"][..], true),
    ] {
        let detail = IN_USE
            .replace("server-1", "pre6A6B6Cpost")
            .replace("\"serverId\":\"pre6A6B6Cpost\"", "\"serverId\":null");
        let server = Server::start(vec![response(&detail), reply(ACCEPTED, "")]);
        let result = changing_client(&server, tokens)
            .attach_volume(
                &RequestContext::new().0,
                AttachVolumeInput {
                    volume_id: "volume-1".into(),
                    server_id: "server-1".into(),
                    no_wait: true,
                },
            )
            .await;
        assert_eq!(
            result.map(|_| ()).map_err(|error| error.write_dispatch()),
            if allowed {
                Ok(())
            } else {
                Err(WriteDispatch::NotSent)
            }
        );
        assert_eq!(server.requests(), if allowed { 2 } else { 1 });
    }
}
