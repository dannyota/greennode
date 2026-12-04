use super::*;

#[tokio::test]
async fn standalone_list_dropped_fields_do_not_block_independent_header() {
    let server = Server::start(vec![
        reply(
            "200 OK",
            r#"{"code":200,"data":{"data":[],"ignored":"independent-header"}}"#,
        ),
        reply("200 OK", EMPTY),
    ]);
    let config = static_config(&server);
    let (ctx, _) = RequestContext::new();
    let result = crate::testing::flow_check_scope(
        "standalone list dropped field",
        &[],
        None,
        RequestContext::with_response_screening(async {
            let mut evidence = Evidence::new();
            list(config.session(), &ctx, &mut evidence).await.unwrap();
            let empty = SourceSet::default();
            let options = Options {
                headers: &[("region", "independent-header")],
                ..Options::with_sources(&empty)
            };
            list_with_options(config.session(), &ctx, &options, true, &mut evidence).await
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(result.is_ok());
}

#[tokio::test]
async fn renewal_ack_dropped_fields_do_not_block_independent_header() {
    let server = Server::start(vec![
        reply("200 OK", r#"{"code":200,"data":{"accountId":123456}}"#),
        reply(
            "200 OK",
            r#"{"code":200,"data":{"successAll":true,"errorAutoRenewResources":[],"ignored":"independent-header"}}"#,
        ),
        reply("200 OK", EMPTY),
    ]);
    let config = static_config(&server);
    let (ctx, _) = RequestContext::new();
    let result = crate::testing::flow_check_scope(
        "renewal dropped field",
        &[],
        None,
        RequestContext::with_response_screening(async {
            let mut evidence = Evidence::new();
            let account = account(config.session(), &ctx, &mut evidence)
                .await
                .unwrap();
            put(
                config.session(),
                &ctx,
                "put-test",
                &account,
                setting(),
                &mut evidence,
            )
            .await
            .unwrap();
            let empty = SourceSet::default();
            let options = Options {
                headers: &[("region", "independent-header")],
                ..Options::with_sources(&empty)
            };
            list_with_options(config.session(), &ctx, &options, true, &mut evidence).await
        }),
    )
    .await;
    assert_eq!(server.requests(), 3);
    assert!(result.is_ok());
}
