use super::*;

#[tokio::test]
async fn region_uuid_or_name_selects_the_catalogue_row_for_renewal() {
    for region in ["region-id-2", "hcm04"] {
        let replies: Vec<Response> = [response(REGIONS)]
            .into_iter()
            .chain(observation(None))
            .chain(quote(GOLD_QUOTE))
            .chain(observation(None))
            .chain(quote(GOLD_QUOTE))
            .chain([response(ACCOUNT), response(ACCEPTED)])
            .chain(observation(Some(1)))
            .collect();
        let count = replies.len();
        let server = Server::start(replies);
        let client = renewal_client(&server);
        let (ctx, _) = RequestContext::new();
        let mut input = GetProjectAutoRenewInput::new("project-1");
        input.region = region.into();
        let state = client
            .get_project_auto_renew(&ctx, input)
            .await
            .unwrap()
            .state
            .unwrap();
        assert_eq!(state.region, "HCM04");
        let mut input = put(true, None, 30000.0);
        input.region = region.into();
        let out = client.put_project_auto_renew(&ctx, input).await.unwrap();
        assert!(out.changed);
        assert_eq!(server.requests(), count);
    }
}

#[tokio::test]
async fn conflicting_project_region_is_refused_before_the_renewal_put() {
    let project = PROJECT.replace("region-id-2", "region-id-1");
    for region in ["region-id-1", "HAN02"] {
        let server = Server::start(vec![
            response(REGIONS),
            projects(&project),
            resources(RESOURCE),
        ]);
        let client = renewal_client(&server);
        let (ctx, _) = RequestContext::new();
        let mut input = put(true, None, 30000.0);
        input.region = region.into();
        let failure = client
            .put_project_auto_renew(&ctx, input)
            .await
            .unwrap_err();
        assert_eq!(
            failure.error().api_error().unwrap().message(),
            "project region identity conflicts"
        );
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), 3);
    }
}
