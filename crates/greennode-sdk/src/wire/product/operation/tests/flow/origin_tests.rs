use super::*;

#[tokio::test]
async fn defaulted_page_does_not_explain_a_producer_id() {
    #[derive(serde::Serialize)]
    struct Page {
        page: i64,
        size: i64,
    }
    let mut observed = Vec::new();
    for default_page in [4, 0] {
        let peer = Fixture::new(&[br#"{"id":"4"}"#, br#"{"id":"final"}"#]);
        let result = flow_check_scope(
            "default page origin",
            &[],
            None,
            crate::RequestContext::with_response_screening(async {
                crate::wire::product::exit::flow::origin::input(
                    &Page { page: 4, size: 0 },
                    Some(&Page {
                        page: default_page,
                        size: 0,
                    }),
                );
                let mut evidence = Evidence::new();
                let reply = peer.producer(&mut evidence).await;
                let _: serde_json::Value = reply
                    .decode_accepted_projection(|body| Ok(serde_json::from_slice(body).unwrap()))
                    .unwrap();
                peer.consumer(Operand::Path("4"), &SourceSet::default(), &mut evidence)
                    .await
                    .is_ok()
            }),
        )
        .await;
        observed.push((result, peer.server.requests()));
    }
    assert_eq!(observed, [(false, 1), (true, 2)]);
}

#[tokio::test]
async fn monitor_quote_discards_unselected_fields_before_flow_registration() {
    let peer = Fixture::new(&[
        br#"{"optimumPrice":4,"ignored":"independent-value"}"#,
        br#"{"id":"final"}"#,
    ]);
    let result = flow_check_scope(
        "monitor quote decoded projection",
        &[],
        None,
        crate::RequestContext::with_response_screening(async {
            let mut evidence = Evidence::new();
            let mut operation = declaration();
            operation.id = "test.monitor.quote";
            execute_with_evidence::<crate::quote::request::monitor::MonitorDocument>(
                peer.runtime(&mut || 0),
                &peer.base,
                &operation,
                &Options::with_sources(&SourceSet::default()),
                &["producer"],
                &[],
                &Source(false, "toy-bearer"),
                bytes::Bytes::new(),
                &mut evidence,
            )
            .await
            .unwrap_or_else(|_| panic!("monitor quote producer failed"));
            peer.consumer(
                Operand::Path("independent-value"),
                &SourceSet::default(),
                &mut evidence,
            )
            .await
            .is_ok()
        }),
    )
    .await;
    assert_eq!((result, peer.server.requests()), (true, 2));
}

#[tokio::test]
async fn equal_prior_origin_explains_later_response_value() {
    let peer = Fixture::new(&[br#"{"id":"key-1"}"#, br#"{"id":"final"}"#]);
    let allowed = flow_check_scope(
        "equal prior origin",
        &[],
        None,
        crate::RequestContext::with_response_screening(async {
            crate::wire::product::exit::flow::origin_text("key-1");
            let mut evidence = Evidence::new();
            let reply = peer.producer(&mut evidence).await;
            let _: serde_json::Value = reply
                .decode_accepted_projection(|body| Ok(serde_json::from_slice(body).unwrap()))
                .unwrap();
            peer.consumer(Operand::Path("key-1"), &SourceSet::default(), &mut evidence)
                .await
                .is_ok()
        }),
    )
    .await;
    assert_eq!((allowed, peer.server.requests()), (true, 2));
}
