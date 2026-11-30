use super::*;
use crate::wire::product::evidence::SigninManifest;

#[tokio::test]
async fn redaction_evidence_detaches_from_the_producing_index() {
    exit::scope(async {
        let values = selected(&["imported-canary"]);
        let manifest = SigninManifest::new(&values).unwrap();
        let mut credentials = sender::SentCredentials::default();
        credentials.import_manifest(&manifest).unwrap();
        let producing = credentials.shared_index();
        let kept = Evidence::from_credentials(&credentials).for_redaction();
        assert!(!kept.credentials().shared_index().same(&producing));
        assert!(kept.text_reflects("imported-canary"));
        assert!(!kept.text_reflects("unrelated text"));
    })
    .await;
}
