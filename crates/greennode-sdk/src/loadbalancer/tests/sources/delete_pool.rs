use super::*;

#[tokio::test]
async fn delete_pool_gated_reads_recheck_listeners_parent_and_absence_independently() {
    let input = |no_wait| DeletePoolInput {
        load_balancer_id: "lb-1".into(),
        pool_id: "pool-1".into(),
        no_wait,
    };
    let server = delete_fixture::server(vec![
        lb("CREATED", "package-1", false),
        pool_doc("CREATED", false),
        listeners_doc(true),
    ]);
    let failure = locked_rotating(&server, 11)
        .delete_pool(&RequestContext::new().0, input(true))
        .await
        .unwrap_err();
    delete_fixture::assert_child_before_write(&server, true);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

    for dirty in 0..2 {
        let server = delete_fixture::server(vec![
            lb("CREATED", "package-1", dirty == 1),
            pool_doc("CREATED", false),
            listeners_doc(dirty == 0),
        ]);
        let failure = locked_rotating(&server, 11)
            .delete_pool(&RequestContext::new().0, input(true))
            .await
            .unwrap_err();
        delete_fixture::assert_child_before_write(&server, true);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }

    let server = delete_fixture::server(vec![
        lb("CREATED", "package-1", false),
        pool_doc("CREATED", false),
        listeners_doc(false),
        response("202 Accepted", ""),
        response("404 Not Found", format!(r#"{{"trace":"{LATE}"}}"#)),
        lb("CREATED", "package-1", false),
    ]);
    let failure = locked_rotating(&server, 14)
        .delete_pool(&RequestContext::new().0, input(false))
        .await
        .unwrap_err();
    delete_fixture::assert_pool_retry(&server, 14);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
}
