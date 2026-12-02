use super::*;
use crate::globalloadbalancer::child::retained_guards::{child, rotating_at};
use crate::globalloadbalancer::tests::{
    child::{child_fixture, empty, ok, servers_with_auth},
    response,
};

#[test]
fn deleting_uses_go_uppercase() {
    assert!(deleting("deletıng"));
    assert!(!deleting("deletßng"));
}

#[tokio::test]
async fn glb_pool_absence_rechecks_the_preflight_group_before_comparison() {
    let fixture = child_fixture();
    for (note, expected) in [("ordinary-note", true), ("toy-final-bearer", false)] {
        let mut group = fixture["group"].clone();
        group["note"] = json!(note);
        let replies = vec![
            ok(&json!([group])),
            ok(&group),
            empty(),
            response("404 Not Found", "{}"),
            ok(&fixture["parent"]),
            empty(),
        ];
        let (client, glb, _) =
            servers_with_auth(replies, vec![], true, rotating_at(6, "toy-final-bearer"));
        let mut child = child(&client);
        let ctx = RequestContext::new().0;
        let group = child
            .sole_group(&ctx, "glb-1", "pool-1", &SourceSet::default())
            .await
            .unwrap();
        let sources = group.sources().unwrap();
        let plan = DeletePlan {
            kind: Kind::Pool,
            glb: "glb-1",
            id: "pool-1",
            pool: "pool-1",
            group: &group,
            sources,
        };
        assert_eq!(
            child
                .check_delete(&ctx, &plan, &mut DeleteContinuation::default())
                .await
                .is_ok_and(|settled| settled),
            expected
        );
        assert_eq!(glb.requests(), if expected { 6 } else { 5 });
    }
}

#[tokio::test]
async fn delete_poll_keeps_the_refused_internal_error_cause() {
    let fixture = child_fixture();
    let replies = vec![
        ok(&json!([fixture["group"]])),
        ok(&fixture["group"]),
        ok(&json!([fixture["pool"]])),
        response(
            "500 Internal Server Error",
            json!({"code":"internal_error", "note":"toy-next-poll-bearer"}).to_string(),
        ),
        empty(),
    ];
    let (client, glb, _) = servers_with_auth(
        replies,
        vec![],
        true,
        rotating_at(5, "toy-next-poll-bearer"),
    );
    let mut child = child(&client);
    let ctx = RequestContext::new().0;
    let group = child
        .sole_group(&ctx, "glb-1", "pool-1", &SourceSet::default())
        .await
        .unwrap();
    let plan = DeletePlan {
        kind: Kind::Pool,
        glb: "glb-1",
        id: "pool-1",
        pool: "pool-1",
        group: &group,
        sources: group.sources().unwrap(),
    };
    let mut continuation = DeleteContinuation::default();
    assert!(matches!(
        child.check_delete(&ctx, &plan, &mut continuation).await,
        Ok(false)
    ));
    let Err(failure) = child.check_delete(&ctx, &plan, &mut continuation).await else {
        panic!("reflected absence authorized a new poll");
    };
    assert_eq!(glb.requests(), 4);
    assert_eq!(
        failure
            .cause
            .as_deref()
            .and_then(Error::api_error)
            .and_then(crate::ApiError::status),
        Some(500)
    );
}

#[tokio::test]
async fn delete_survivor_body_limit_preserves_the_survivor_error() {
    let fixture = child_fixture();
    let replies = vec![
        ok(&json!([fixture["group"]])),
        ok(&fixture["group"]),
        empty(),
        response("404 Not Found", "{}"),
        crate::wire::test_server::Server::oversized("200 OK"),
    ];
    let (client, glb, _) =
        servers_with_auth(replies, vec![], true, rotating_at(6, "toy-unused-bearer"));
    let mut child = child(&client);
    let ctx = RequestContext::new().0;
    let group = child
        .sole_group(&ctx, "glb-1", "pool-1", &SourceSet::default())
        .await
        .unwrap();
    let plan = DeletePlan {
        kind: Kind::Pool,
        glb: "glb-1",
        id: "pool-1",
        pool: "pool-1",
        group: &group,
        sources: group.sources().unwrap(),
    };
    let Err(failure) = child
        .check_delete(&ctx, &plan, &mut DeleteContinuation::default())
        .await
    else {
        panic!("oversized survivor response settled deletion");
    };
    assert_eq!(glb.requests(), 5);
    let cause = failure.cause.unwrap();
    assert_eq!(cause.http_status(), Some(http::StatusCode::OK));
    assert!(cause.is_body_too_large());
}

#[tokio::test]
async fn glb_final_survivor_read_rechecks_the_original_absence_reply() {
    let fixture = child_fixture();
    for (body, expected) in [
        (json!({"code":"internal_error"}), Ok(true)),
        (
            json!({"code":"internal_error", "note":"toy-final-bearer"}),
            Err("delete absence could not be proven"),
        ),
    ] {
        let replies = vec![
            ok(&json!([fixture["group"]])),
            ok(&fixture["group"]),
            empty(),
            response("500 Internal Server Error", body.to_string()),
            ok(&fixture["parent"]),
            empty(),
        ];
        let (client, glb, _) =
            servers_with_auth(replies, vec![], true, rotating_at(6, "toy-final-bearer"));
        let ctx = RequestContext::new().0;
        let mut child = child(&client);
        let group = child
            .sole_group(&ctx, "glb-1", "pool-1", &SourceSet::default())
            .await
            .unwrap();
        let sources = group.sources().unwrap();
        let plan = DeletePlan {
            kind: Kind::Pool,
            glb: "glb-1",
            id: "pool-1",
            pool: "pool-1",
            group: &group,
            sources,
        };
        assert_eq!(
            child
                .check_delete(&ctx, &plan, &mut DeleteContinuation::default())
                .await
                .map_err(|error| error.reason),
            expected
        );
        assert_eq!(glb.requests(), if expected.is_ok() { 6 } else { 5 });
    }
}
