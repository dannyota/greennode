use super::*;

async fn check_registry_collection_names(user: bool) {
    for body in [
        r#"{"data":[],"liſtData":null,"totalPage":0,"totalItem":0}"#,
        r#"{"liſtData":[],"totalPage":0,"totalItem":0}"#,
    ] {
        let server = Server::start(vec![response("200 OK", body)]);
        let registry = client(&server);
        let ctx = RequestContext::new().0;
        if user {
            assert!(
                registry
                    .list_users(&ctx, ListUsersInput::default())
                    .await
                    .is_err()
            );
        } else {
            assert!(
                registry
                    .list_repositories(&ctx, ListRepositoriesInput::default())
                    .await
                    .is_err()
            );
        }
        let server = Server::start(vec![
            response("500 Internal Server Error", "{}"),
            response("200 OK", body),
        ]);
        let registry = client(&server);
        if user {
            let error = registry
                .delete_user(&ctx, DeleteUserInput::new("user-1"))
                .await
                .unwrap_err();
            assert_ne!(error.error().class(), ErrorClass::NotFound);
        } else {
            let error = registry
                .get_repository(&ctx, GetRepositoryInput::new("repo-1"))
                .await
                .unwrap_err();
            assert_ne!(error.error().class(), ErrorClass::NotFound);
        }
    }
}

#[tokio::test]
async fn repository_collection_rejects_folded_variants() {
    check_registry_collection_names(false).await;
}

#[tokio::test]
async fn user_collection_rejects_folded_variants() {
    check_registry_collection_names(true).await;
}

#[tokio::test]
async fn lone_folded_collection_is_an_invalid_guard_response() {
    let body = r#"{"liſtData":[],"totalPage":0,"totalItem":0}"#;
    for user in [false, true] {
        let server = Server::start(vec![response("200 OK", body)]);
        let registry = client(&server);
        let ctx = RequestContext::new().0;
        let mut evidence = Evidence::new();
        let error = if user {
            registry
                .fallback_inventory::<super::reads::Users, ()>(
                    &ctx,
                    ("test", "v1/user"),
                    &[],
                    &mut evidence,
                    &SourceSet::default(),
                )
                .await
                .err()
                .unwrap()
        } else {
            registry
                .fallback_inventory::<Repositories, ()>(
                    &ctx,
                    ("test", "v1/repository"),
                    &[],
                    &mut evidence,
                    &SourceSet::default(),
                )
                .await
                .err()
                .unwrap()
        };
        assert_eq!(
            error.error().api_error().map(|api| api.code()),
            Some("InvalidResponse")
        );
    }
}
