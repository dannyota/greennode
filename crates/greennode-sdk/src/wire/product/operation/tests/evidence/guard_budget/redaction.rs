use super::*;
use crate::wire::product::evidence::{HeldRoles, Redactor, SigninManifest};

#[tokio::test]
async fn redaction_evidence_detaches_from_the_producing_index() {
    exit::scope(async {
        let values = selected(&["imported-canary"]);
        let manifest = SigninManifest::new(&values).unwrap();
        let mut credentials = sender::SentCredentials::default();
        credentials.import_manifest(&manifest).unwrap();
        let producing = credentials.shared_index();
        let kept = Evidence::from_credentials(&credentials).held(HeldRoles::All);
        assert!(!kept.credentials().shared_index().same(&producing));
        assert!(kept.text_reflects("imported-canary"));
        assert!(!kept.text_reflects("unrelated text"));
    })
    .await;
}

#[tokio::test]
async fn every_role_filtered_held_copy_detaches_from_the_producing_index() {
    exit::scope(async {
        let values = selected(&["imported-canary"]);
        let manifest = SigninManifest::new(&values).unwrap();
        let mut credentials = sender::SentCredentials::default();
        credentials.import_manifest(&manifest).unwrap();
        let producing = credentials.shared_index();
        let evidence = Evidence::from_credentials(&credentials);
        for roles in [
            HeldRoles::All,
            HeldRoles::Transport,
            HeldRoles::WithoutOperationPasswords,
        ] {
            let mut held = evidence.held(roles);
            assert!(!held.credentials().shared_index().same(&producing));
            held.mark_incomplete();
            assert!(held.text_reflects("unrelated text"));
            assert!(held.id_reflects("unrelated-id"));
            assert!(!held.can_retain_partial());
            assert!(held.credential_forms_reflect("unrelated text"));
        }
    })
    .await;
}

#[tokio::test]
async fn held_evidence_keeps_an_incomplete_scope_after_leaving_it() {
    let held = exit::scope(async {
        let evidence = Evidence::new();
        let too_large = selected(&[&"!".repeat(262_145)]);
        assert!(
            exit::current_index()
                .unwrap()
                .admit(&too_large, true)
                .is_none()
        );
        assert!(!evidence.can_retain_partial());
        evidence.held(HeldRoles::All)
    })
    .await;
    assert!(held.text_reflects("plain display"));
    assert!(held.id_reflects("plain-id"));
    assert!(!held.can_retain_partial());
}
