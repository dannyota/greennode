use super::*;

#[tokio::test]
async fn registry_fallback_rechecks_server_error_before_inventory() {
    for delete in [false, true] {
        let server = Server::start(vec![
            response(
                "500 Internal Server Error",
                r#"{"message":"synthetic-bearer-1"}"#,
            ),
            response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
        ]);
        let client = client_with(
            &server,
            ConfigOptions::default()
                .with_credentials_provider(Arc::new(SequenceProvider::default())),
        );
        let ctx = RequestContext::new().0;
        let (error, dispatch) = if delete {
            let (error, _, dispatch) = client
                .delete_user(&ctx, DeleteUserInput::new("user-1"))
                .await
                .unwrap_err()
                .into_parts();
            (error, dispatch)
        } else {
            let (error, _, dispatch) = client
                .get_repository(&ctx, GetRepositoryInput::new("repo-1"))
                .await
                .unwrap_err()
                .into_parts();
            (error, dispatch)
        };
        assert_eq!(server.requests(), 1, "delete user: {delete}");
        assert!(!error.has_identity(ErrorClass::NotFound));
        assert_eq!(error.api_error().and_then(|api| api.status()), Some(500));
        assert!(!format!("{error:?}").contains("synthetic-bearer-1"));
        assert_eq!(
            dispatch,
            if delete {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotAWrite
            },
        );
    }
}

#[tokio::test]
async fn create_user_rechecks_earlier_name_page_before_continuing() {
    let server = Server::start(vec![
        response("200 OK", r#"[{"uuid":"policy-1","action":"pull"}]"#),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"user-1","name":"other-user","description":"synthetic-bearer-2"}],"page":1,"totalPage":2,"totalItem":2}"#,
        ),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"user-2","name":"another-user"}],"page":2,"totalPage":2,"totalItem":2}"#,
        ),
    ]);
    let client = client_with(
        &server,
        ConfigOptions::default().with_credentials_provider(Arc::new(SequenceProvider::default())),
    );
    let failure = client
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["pull".into()])],
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 2);
}
