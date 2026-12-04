use super::*;

#[tokio::test]
async fn compute_inventory_lists_ignore_dropped_fields() {
    let cases = [
        (
            "keys",
            include_str!("../../../../tests/fixtures/compute/list-ssh-keys.json"),
            "key-1",
        ),
        (
            "users",
            include_str!("../../../../tests/fixtures/compute/list-user-images.json"),
            "image-1",
        ),
        (
            "os",
            include_str!("../../../../tests/fixtures/compute/list-os-images.json"),
            "image-1",
        ),
        (
            "gpu",
            include_str!("../../../../tests/fixtures/compute/list-gpu-images.json"),
            "image-1",
        ),
        (
            "policies",
            include_str!("../../../../tests/fixtures/compute/list-server-group-policies.json"),
            "policy-1",
        ),
    ];
    let mut observed = Vec::new();
    for (kind, fixture, known_id) in cases {
        let mut first: serde_json::Value = serde_json::from_str(fixture).unwrap();
        first["ignored"] = serde_json::json!("independent-server");
        let third = serde_json::json!({"data":{"uuid":known_id}}).to_string();
        let server = TestServer::start(vec![
            response(&first.to_string()),
            response(r#"{"data":{"uuid":"independent-server"}}"#),
            response(&third),
        ]);
        let client = client(&server);
        let ctx = RequestContext::new().0;
        let (independent, known) = crate::testing::flow_check_scope(
            "compute list projection",
            &[],
            None,
            RequestContext::with_response_screening(async {
                match kind {
                    "keys" => client
                        .list_ssh_keys(&ctx, ListSshKeysInput::default())
                        .await
                        .map(drop)
                        .unwrap(),
                    "users" => client
                        .list_user_images(&ctx, ListUserImagesInput::default())
                        .await
                        .map(drop)
                        .unwrap(),
                    "os" => client
                        .list_os_images(&ctx, ListOsImagesInput::default())
                        .await
                        .map(drop)
                        .unwrap(),
                    "gpu" => client
                        .list_gpu_images(&ctx, ListGpuImagesInput::default())
                        .await
                        .map(drop)
                        .unwrap(),
                    "policies" => client
                        .list_server_group_policies(&ctx, ListServerGroupPoliciesInput::default())
                        .await
                        .map(drop)
                        .unwrap(),
                    _ => unreachable!(),
                }
                let independent = client
                    .get_server(&ctx, GetServerInput::new("independent-server"))
                    .await;
                let known = client.get_server(&ctx, GetServerInput::new(known_id)).await;
                (independent, known)
            }),
        )
        .await;
        let refused = known.err().is_some_and(|failure| {
            failure
                .error()
                .api_error()
                .is_some_and(|api| api.code() == "ResponseSourceCheck")
        });
        observed.push((server.requests(), independent.is_ok(), refused));
    }
    assert_eq!(observed, [(2, true, true); 5]);
}

#[tokio::test]
async fn flavor_zone_list_ignores_dropped_fields_in_flow_check() {
    let server = TestServer::start(vec![
        response(
            r#"{"flavorZones":[{"id":"flavor-1","zoneId":"zone-1","ignored":"independent-server"}]}"#,
        ),
        response(r#"{"data":{"uuid":"independent-server"}}"#),
        response(r#"{"data":{"uuid":"flavor-1"}}"#),
    ]);
    let client = client(&server);
    let ctx = RequestContext::new().0;
    let (independent, known) = crate::testing::flow_check_scope(
        "compute flavor zone projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .list_flavor_zones(&ctx, ListFlavorZonesInput::default())
                .await
                .unwrap();
            let independent = client
                .get_server(&ctx, GetServerInput::new("independent-server"))
                .await;
            let known = client
                .get_server(&ctx, GetServerInput::new("flavor-1"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn server_group_reads_ignore_dropped_fields_in_flow_check() {
    let mut observed = Vec::new();
    for list in [false, true] {
        let first = if list {
            r#"{"listData":[{"uuid":"group-1","name":"derived-group","ignored":"independent-server"}],"page":1,"pageSize":10,"totalPage":1,"totalItem":1}"#
        } else {
            r#"{"data":{"uuid":"group-1","name":"derived-group","ignored":"independent-server"}}"#
        };
        let server = TestServer::start(vec![
            response(first),
            response(r#"{"data":{"uuid":"independent-server"}}"#),
            response(r#"{"data":{"uuid":"group-1"}}"#),
        ]);
        let client = client(&server);
        let ctx = RequestContext::new().0;
        let (independent, known) = crate::testing::flow_check_scope(
            "compute group projection",
            &[],
            None,
            RequestContext::with_response_screening(async {
                if list {
                    client
                        .list_server_groups(&ctx, ListServerGroupsInput::default())
                        .await
                        .unwrap();
                } else {
                    client
                        .get_server_group(&ctx, GetServerGroupInput::new("group-1"))
                        .await
                        .unwrap();
                }
                let independent = client
                    .get_server(&ctx, GetServerInput::new("independent-server"))
                    .await;
                let known = client
                    .get_server(&ctx, GetServerInput::new("derived-group"))
                    .await;
                (independent, known)
            }),
        )
        .await;
        let refused = known.err().is_some_and(|failure| {
            failure
                .error()
                .api_error()
                .is_some_and(|api| api.code() == "ResponseSourceCheck")
        });
        observed.push((server.requests(), independent.is_ok(), refused));
    }
    assert_eq!(observed, [(2, true, true), (2, true, true)]);
}

#[tokio::test]
async fn console_log_ignores_dropped_fields_in_flow_check() {
    let server = TestServer::start(vec![
        response(r#"{"data":"known-log-value","ignored":"independent-server"}"#),
        response(r#"{"data":{"uuid":"independent-server"}}"#),
        response(r#"{"data":{"uuid":"known-log-value"}}"#),
    ]);
    let client = client(&server);
    let ctx = RequestContext::new().0;
    let (independent, known) = crate::testing::flow_check_scope(
        "compute console projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .get_server_console_log(&ctx, GetServerConsoleLogInput::new("server-1"))
                .await
                .unwrap();
            let independent = client
                .get_server(&ctx, GetServerInput::new("independent-server"))
                .await;
            let known = client
                .get_server(&ctx, GetServerInput::new("known-log-value"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 3);
    assert!(independent.is_ok());
    assert!(known.is_ok());
}

#[tokio::test]
async fn ssh_key_detail_ignores_dropped_fields_in_flow_check() {
    let server = TestServer::start(vec![
        response(r#"{"data":{"id":"key-1","name":"derived-key","ignored":"independent-server"}}"#),
        response(r#"{"data":{"uuid":"independent-server"}}"#),
        response(r#"{"data":{"uuid":"key-1"}}"#),
    ]);
    let client = client(&server);
    let ctx = RequestContext::new().0;
    let (independent, known) = crate::testing::flow_check_scope(
        "compute key projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .get_ssh_key(&ctx, GetSshKeyInput::new("key-1"))
                .await
                .unwrap();
            let independent = client
                .get_server(&ctx, GetServerInput::new("independent-server"))
                .await;
            let known = client
                .get_server(&ctx, GetServerInput::new("derived-key"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn server_detail_ignores_dropped_fields_in_flow_check() {
    let server = TestServer::start(vec![
        response(
            r#"{"data":{"uuid":"server-1","name":"derived-server","ignored":"independent-server"}}"#,
        ),
        response(r#"{"data":{"uuid":"independent-server"}}"#),
        response(r#"{"data":{"uuid":"server-1"}}"#),
    ]);
    let client = client(&server);
    let ctx = RequestContext::new().0;
    let (independent, known) = crate::testing::flow_check_scope(
        "compute server projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .get_server(&ctx, GetServerInput::new("server-1"))
                .await
                .unwrap();
            let independent = client
                .get_server(&ctx, GetServerInput::new("independent-server"))
                .await;
            let known = client
                .get_server(&ctx, GetServerInput::new("derived-server"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn server_page_ignores_dropped_fields_in_flow_check() {
    let server = TestServer::start(vec![
        response(
            r#"{"listData":[{"uuid":"server-1","ignored":"independent-server"}],"page":1,"pageSize":10,"totalPage":1,"totalItem":1}"#,
        ),
        response(r#"{"data":{"uuid":"independent-server"}}"#),
        response(r#"{"data":{"uuid":"server-1"}}"#),
    ]);
    let client = client(&server);
    let ctx = RequestContext::new().0;
    let (independent, known) = crate::testing::flow_check_scope(
        "compute server page projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .list_servers(&ctx, ListServersInput::default())
                .await
                .unwrap();
            let independent = client
                .get_server(&ctx, GetServerInput::new("independent-server"))
                .await;
            let known = client
                .get_server(&ctx, GetServerInput::new("server-1"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn list_servers_default_page_does_not_explain_a_response_id() {
    let mut observed = Vec::new();
    for page in [0, 4] {
        let id = page.to_string();
        let body = format!(
            r#"{{"listData":[{{"uuid":"{id}"}}],"page":{},"pageSize":10000,"totalPage":4,"totalItem":1}}"#,
            page.max(1)
        );
        let reply = format!(r#"{{"data":{{"uuid":"{id}"}}}}"#);
        let server = TestServer::start(vec![response(&body), response(&reply)]);
        let client = client(&server);
        let ctx = RequestContext::new().0;
        let result = crate::testing::flow_check_scope(
            "server page origin",
            &[],
            None,
            RequestContext::with_response_screening(async {
                client
                    .list_servers(&ctx, ListServersInput { page, size: 0 })
                    .await
                    .unwrap();
                client
                    .get_server(&ctx, GetServerInput::new(&id))
                    .await
                    .is_ok()
            }),
        )
        .await;
        observed.push((result, server.requests()));
    }
    assert_eq!(observed, [(false, 1), (true, 2)]);
}
