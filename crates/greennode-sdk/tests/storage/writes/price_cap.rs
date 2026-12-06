use super::*;

#[tokio::test]
async fn create_project_reports_baseline_price_cap() {
    let server = Server::start(catalog_replies(&[EMPTY, GOLD_QUOTE]));
    let (ctx, _) = RequestContext::new();
    let mut input = CreateProjectInput::new("Gold", 30);
    input.name = "backups".into();
    let failure = client(&server)
        .create_project(&ctx, input)
        .await
        .unwrap_err();
    let advice = failure
        .error()
        .detail::<greennode_sdk::RecoveryAdvice>()
        .unwrap();
    assert_eq!(
        advice.message(),
        "greennode: quoted price is above MaxPrice: storage.CreateProject: total 30000 VND exceeds MaxPrice 0 VND"
    );
}
