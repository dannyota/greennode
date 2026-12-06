use super::*;
use crate::wire::product::decision;

async fn revoked_outer<F: Future<Output = ()>>(inner: F) {
    scope(async {
        decision::revoke();
        assert!(decision::revoked());
        inner.await;
    })
    .await;
}

#[tokio::test]
async fn isolated_scope_keeps_the_outer_revocation() {
    revoked_outer(isolated_scope(async {
        assert!(decision::revoked());
        assert!(with_decision(|_| ()).is_some());
    }))
    .await;
}

#[tokio::test]
async fn isolated_scope_verification_refuses_after_an_outer_revocation() {
    revoked_outer(async {
        let result = isolated_scope(verify("", async { Ok::<(), Failure<()>>(()) })).await;
        assert!(result.is_err());
    })
    .await;
}

#[tokio::test]
async fn seed_failure_scope_keeps_the_outer_revocation() {
    revoked_outer(admission_seed_failure_scope(async {
        assert!(decision::revoked());
    }))
    .await;
}

#[tokio::test]
async fn matcher_fixture_scope_keeps_the_outer_revocation() {
    revoked_outer(matcher_fixture_scope(async {
        assert!(decision::revoked());
    }))
    .await;
}

#[tokio::test]
async fn replacement_scopes_have_no_decision_without_an_outer_scope() {
    isolated_scope(async {
        decision::revoke();
        assert!(!decision::revoked());
        assert!(with_decision(|_| ()).is_none());
    })
    .await;
    admission_seed_failure_scope(async {
        decision::revoke();
        assert!(!decision::revoked());
        assert!(with_decision(|_| ()).is_none());
    })
    .await;
    matcher_fixture_scope(async {
        decision::revoke();
        assert!(!decision::revoked());
        assert!(with_decision(|_| ()).is_none());
    })
    .await;
}

#[tokio::test]
async fn a_fresh_scope_starts_unrevoked_with_a_decision() {
    scope(async {
        assert!(!decision::revoked());
        assert!(with_decision(|_| ()).is_some());
    })
    .await;
}
