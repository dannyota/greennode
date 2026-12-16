use super::*;

#[tokio::test]
async fn policy_replacement_reports_a_definite_refusal_when_status_is_hidden() {
    let policy = br#"{"id":"pol-1","name":"reader","description":"old","manager":"user","statements":[{"effect":"allow","actions":["iam:ListActions"],"resources":["*"]}]}"#;
    let server = Server::start(vec![
        caller(),
        response("200 OK", policy),
        catalog(),
        response("200 OK", b"[]"),
        response("200 OK", b"[]"),
        response("200 OK", b"[]"),
        response("403 Forbidden", b"{}"),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = UpdatePolicyInput::new(POLICY_ID);
    input.description = Some("new".into());
    let failure = client(&server, "403")
        .update_policy(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 7);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_class(ErrorClass::PermissionDenied));
    assert!(!failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.error().api_error().unwrap().status(), None);
}

#[tokio::test]
async fn policy_writes_reject_reserved_condition_keys_before_requests() {
    let server = Server::start(vec![]);
    let api = client(&server, BEARER);
    let (ctx, _) = RequestContext::new();
    let mut create = input();
    create.statements[0].condition = Some(
        [(
            "equals".into(),
            Value::Object(
                [
                    ("!ordinary".into(), Value::from(1)),
                    ("$serde_json::private::RawValue".into(), Value::from(0)),
                ]
                .into_iter()
                .collect(),
            ),
        )]
        .into_iter()
        .collect(),
    );
    let statements = create.statements.clone();
    let failure = api.create_policy(&ctx, create).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
    let mut update = UpdatePolicyInput::new(POLICY_ID);
    update.statements = Some(statements);
    let failure = api.update_policy(&ctx, update).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
    let server = Server::start(vec![response("403 Forbidden", b"{}")]);
    let mut valid = input();
    valid.statements[0].condition = Some(
        [(
            "equals".into(),
            json!({"field": "$serde_json::private::RawValue"}),
        )]
        .into_iter()
        .collect(),
    );
    let _ = client(&server, BEARER).create_policy(&ctx, valid).await;
    assert_eq!(server.requests(), 1);
}
