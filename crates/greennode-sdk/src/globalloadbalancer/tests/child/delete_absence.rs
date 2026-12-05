use super::*;

#[tokio::test]
async fn pool_delete_reconciles_clean_nonstandard_detail_500() {
    let f = child_fixture();
    let mut replies = catalog(&f);
    replies.extend([
        ok(&json!([f["pool"]])),
        ok(&f["pool"]),
        empty(),
        ok(&json!([f["group"]])),
        ok(&f["group"]),
        response("202 Accepted", "accepted"),
        empty(),
        response("500 Internal Server Error", r#"{"code":"other_error"}"#),
        ok(&f["parent"]),
        empty(),
    ]);
    let (client, glb, regional) = servers(replies, vec![], true, TOKEN);
    let output = client
        .delete_pool(
            &RequestContext::new().0,
            DeletePoolInput::new("glb-1", "pool-1"),
        )
        .await
        .unwrap();
    assert!(output.deleted);
    assert_eq!(glb.requests(), 13);
    assert_eq!(regional.requests(), 0);
}

#[tokio::test]
async fn pool_delete_requires_a_complete_group_list() {
    let f = child_fixture();
    let mut glb = catalog(&f);
    glb.extend([
        ok(&json!([f["pool"]])),
        ok(&f["pool"]),
        empty(),
        ok(&json!([f["group"]])),
        ok(&f["group"]),
        response("202 Accepted", ""),
        empty(),
        internal(),
        ok(&f["parent"]),
        gone(),
    ]);
    let (client, glb, _) = servers(glb, vec![], true, TOKEN);
    let failure = client
        .delete_pool(
            &RequestContext::new().0,
            DeletePoolInput::new("glb-1", "pool-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(glb.requests(), 13);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
}

#[tokio::test]
async fn listener_delete_rejects_unproven_parent_404() {
    let (client, glb, regional) =
        servers(vec![response("404 Not Found", "{}")], vec![], true, TOKEN);
    let failure = client
        .delete_listener(
            &RequestContext::new().0,
            DeleteListenerInput::new("glb-1", "listener-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(glb.requests(), 1);
    assert_eq!(regional.requests(), 0);
}

#[tokio::test]
async fn listener_delete_rejects_unproven_child_preflight_404() {
    let f = child_fixture();
    let mut replies = catalog(&f);
    replies.push(response("404 Not Found", "{}"));
    let (client, glb, regional) = servers(replies, vec![], true, TOKEN);
    let failure = client
        .delete_listener(
            &RequestContext::new().0,
            DeleteListenerInput::new("glb-1", "listener-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(glb.requests(), 4);
    assert_eq!(regional.requests(), 0);
}

#[tokio::test]
async fn reflective_internal_error_cannot_settle_a_pool_delete() {
    let f = child_fixture();
    let mut glb = catalog(&f);
    glb.extend([
        ok(&json!([f["pool"]])),
        ok(&f["pool"]),
        empty(),
        ok(&json!([f["group"]])),
        ok(&f["group"]),
        response("202 Accepted", ""),
        empty(),
        internal(),
        ok(&f["parent"]),
        response(
            "500 Internal Server Error",
            json!({"code":"internal_error","message":TOKEN}).to_string(),
        ),
    ]);
    let (client, glb, _) = servers(glb, vec![], true, TOKEN);
    let failure = client
        .delete_pool(
            &RequestContext::new().0,
            DeletePoolInput::new("glb-1", "pool-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(glb.requests(), 13);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
}

#[tokio::test]
async fn glb_pool_delete_404_is_unconfirmed() {
    let f = child_fixture();
    let mut replies = catalog(&f);
    replies.extend([
        ok(&json!([f["pool"]])),
        ok(&f["pool"]),
        empty(),
        ok(&json!([f["group"]])),
        ok(&f["group"]),
        response("404 Not Found", "{}"),
    ]);
    let (client, glb, regional) = servers(replies, vec![], true, TOKEN);
    let failure = client
        .delete_pool(
            &RequestContext::new().0,
            DeletePoolInput::new("glb-1", "pool-1"),
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(glb.requests(), 9);
    assert_eq!(regional.requests(), 0);
}

#[tokio::test]
async fn delete_pool_requires_complete_group_list_after_pool_disappears() {
    let f = child_fixture();
    for code in ["empty", "internal_error", "other_error"] {
        let mut glb = catalog(&f);
        glb.extend([
            ok(&json!([f["pool"]])),
            ok(&f["pool"]),
            empty(),
            ok(&json!([f["group"]])),
            ok(&f["group"]),
            response("202 Accepted", ""),
            empty(),
            internal(),
            ok(&f["parent"]),
            if code == "empty" {
                empty()
            } else {
                response(
                    "500 Internal Server Error",
                    json!({"code": code}).to_string(),
                )
            },
        ]);
        let (client, glb, regional) = servers(glb, vec![], true, TOKEN);
        let (ctx, _) = RequestContext::new();
        let result = client
            .delete_pool(&ctx, DeletePoolInput::new("glb-1", "pool-1"))
            .await;
        if code == "empty" {
            assert!(result.unwrap().deleted);
        } else {
            let failure = result.unwrap_err();
            assert!(failure.error().has_identity(ErrorClass::NotSettled));
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(!failure.partial().unwrap().deleted);
        }
        assert!(glb.heads()[8].starts_with(format!("DELETE {ROOT}{POOL} ").as_bytes()));
        assert_eq!(glb.requests(), 13);
        assert_eq!(regional.requests(), 0);
    }
}
