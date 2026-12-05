use super::*;

#[tokio::test]
async fn vks_quota_error_screening_covers_the_rebuilt_status_suffix() {
    let server = Server::start(vec![response("403 Forbidden", "{}")]);
    let (ctx, _) = RequestContext::new();
    let failure = test_client(&server, "hcm-3", "403)")
        .get_quota(&ctx, GetQuotaInput)
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(403));
    assert!(!api.to_string().contains("403)"));
}
