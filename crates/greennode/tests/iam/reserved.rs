use super::{BEARER, invoke_with_options};
use greennode_sdk::testing::{Server, flow_check_scope, with_service_account_loopback};
use greennode_sdk::{ConfigOptions, Secret, ServiceAccountAuth};
use serde_json::Value;
use std::process::ExitCode;

#[tokio::test]
async fn reserved_keys_in_input_documents_fail_before_requests() {
    let path = std::env::temp_dir().join(format!(
        "greennode-policy-intake-{}",
        getrandom::u64().unwrap()
    ));
    let server = Server::start(vec![]);
    let auth = Server::start(vec![]);
    let options = || {
        with_service_account_loopback(
            ConfigOptions::default().with_service_account(ServiceAccountAuth::new(
                "toy-client".into(),
                Secret::new("toy-secret"),
            )),
            &auth,
        )
    };
    for input in [
        r#"{"Name":"reader","Statements":[{"condition":{"equals":{"region":"a","$serde_json::private::RawValue":"b"}}}]}"#,
        r#"{"Name":{"a":1,"$serde_json::private::RawValue":2}}"#,
        r#"{"Name":"reader","ignored":{"a":1,"$serde_json::private::RawValue":2}}"#,
    ] {
        std::fs::write(&path, input).unwrap();
        let file = format!("file://{}", path.display());
        for json in [input, file.as_str()] {
            let (exit, stdout, stderr) = flow_check_scope(
                "IAM reserved input",
                None,
                invoke_with_options(
                    &[
                        "iam",
                        "create-policy",
                        "--name",
                        "override",
                        "--cli-input-json",
                        json,
                    ],
                    &server,
                    BEARER,
                    options(),
                ),
            )
            .await;
            assert_eq!(exit, ExitCode::from(2));
            assert!(stdout.is_empty());
            let error: Value = serde_json::from_slice(&stderr).unwrap();
            assert_eq!(error["error"]["code"], "InvalidUsage");
        }
    }
    std::fs::write(&path, r#"{"statements":[{"condition":{"equals":{"region":"a","$serde_json::private::RawValue":"b"}}}]}"#).unwrap();
    let (exit, stdout, stderr) = flow_check_scope(
        "IAM reserved document",
        None,
        invoke_with_options(
            &[
                "iam",
                "create-policy",
                "--name",
                "reader",
                "--document-file",
                path.to_str().unwrap(),
            ],
            &server,
            BEARER,
            options(),
        ),
    )
    .await;
    std::fs::remove_file(path).unwrap();
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    let error: Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(error["error"]["code"], "InvalidUsage");
    assert_eq!(server.requests(), 0);
    assert_eq!(auth.requests(), 0);
}
