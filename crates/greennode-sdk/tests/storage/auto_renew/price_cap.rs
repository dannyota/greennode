use super::*;

#[tokio::test]
async fn renewal_reports_baseline_price_cap() {
    let server = Server::start(
        [response(REGIONS)]
            .into_iter()
            .chain(observation(None))
            .chain(quote(GOLD_QUOTE))
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let failure = renewal_client(&server)
        .put_project_auto_renew(&ctx, put(true, None, 0.0))
        .await
        .unwrap_err();
    let advice = failure
        .error()
        .detail::<greennode_sdk::RecoveryAdvice>()
        .unwrap();
    assert_eq!(
        advice.message(),
        "greennode: quoted price is above MaxPrice: storage.PutProjectAutoRenew: renewal estimate exceeds MaxPrice"
    );
}
