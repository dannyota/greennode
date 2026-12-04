use super::*;

#[tokio::test]
#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
async fn project_metadata_ignores_dropped_fields_in_flow_check() {
    use crate::network::inventory::{InventoryRead, InventoryStyle, Selection};
    use crate::wire::product::guard::SourceSet;
    let data = r#"{"projects":[{"projectId":"proj-1","region":"hcm-3","userId":918,"ignored":"independent-value"}]}"#;
    let project = Arc::new(Server::start(vec![response("200 OK", data)]));
    let endpoint = Arc::new(Server::start(vec![
        response("200 OK", r#"{"data":[]}"#),
        response("200 OK", "{}"),
    ]));
    let options = rotated_options(usize::MAX).with_project_id("proj-1".into());
    let options = with_product_loopback(Product::Vserver, options, &project);
    let options = with_product_loopback(Product::Vnetwork, options, &endpoint);
    let client = Client::new(&Config::new(options).unwrap());
    let endpoint_origin = endpoint.origin.clone();
    let task = tokio::spawn(crate::testing::flow_check_scope(
        "project metadata projection",
        &[],
        None,
        async move {
            RequestContext::with_response_screening(async {
                let ctx = RequestContext::new().0;
                client
                    .list_endpoint_tags(&ctx, ListEndpointTagsInput::new("enp-clean"))
                    .await
                    .unwrap();
                let mut evidence = client.request_evidence(&ctx).unwrap();
                let route = InventoryRead {
                    id: "network.GetEndpoint",
                    template: "vnetwork/v1/{}/{}/endpoints/{}",
                    style: InventoryStyle::Plain,
                };
                let base = crate::endpoint::Base::parse(&endpoint_origin).unwrap();
                client
                    .inventory(
                        &ctx,
                        &base,
                        route,
                        Selection::path(
                            &["zone-unrelated", "project-unrelated", "independent-value"],
                            &SourceSet::default(),
                        ),
                        &mut evidence,
                        |_, _| Ok(()),
                    )
                    .await
            })
            .await
        },
    ));
    let result = task.await;
    assert_eq!((project.requests(), endpoint.requests()), (1, 2));
    assert!(result.unwrap().is_ok());
}

#[tokio::test]
#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
async fn endpoint_delete_ignores_create_only_fields_in_flow_check() {
    use crate::network::inventory::{InventoryRead, InventoryStyle, Selection};
    use crate::wire::product::guard::SourceSet;

    let project = Server::start(vec![response("200 OK", PROJECT)]);
    let row = ENDPOINT_ROW.replace(
        r#""endpointName":"demo""#,
        r#""endpointName":"independent-value""#,
    );
    let endpoint = Server::start(vec![
        response("200 OK", ENDPOINT_REGIONS),
        response("200 OK", &row),
        response("200 OK", r#"{"success":true,"code":0}"#),
        response("200 OK", NO_NATS),
        response("200 OK", "{}"),
    ]);
    let client = endpoint_session(&project, &endpoint);
    let ctx = RequestContext::new().0;
    let result = crate::testing::flow_check_scope(
        "endpoint delete projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .delete_endpoint(&ctx, DeleteEndpointInput::new(PAID_ENDPOINT, PAID_VPC))
                .await
                .unwrap();
            let mut evidence = client.request_evidence(&ctx).unwrap();
            let route = InventoryRead {
                id: "network.GetEndpoint",
                template: "vnetwork/v1/{}/{}/endpoints/{}",
                style: InventoryStyle::Plain,
            };
            let base = crate::endpoint::Base::parse(&endpoint.origin).unwrap();
            client
                .inventory(
                    &ctx,
                    &base,
                    route,
                    Selection::path(
                        &["zone-unrelated", "project-unrelated", "independent-value"],
                        &SourceSet::default(),
                    ),
                    &mut evidence,
                    |_, _| Ok(()),
                )
                .await
        }),
    )
    .await;
    assert_eq!((project.requests(), endpoint.requests()), (1, 5));
    assert!(result.is_ok());
}
