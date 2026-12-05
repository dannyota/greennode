use super::{BEARER, fixture, invoke, response};
use greennode_sdk::testing::{Response, Server};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::ExitCode;

#[derive(Deserialize)]
struct Case {
    name: String,
    args: Vec<String>,
    exit: u8,
    replies: Vec<Reply>,
}

#[derive(Deserialize)]
struct Reply {
    method: String,
    route: String,
    status: u16,
    #[serde(default)]
    body: Value,
    #[serde(rename = "rawBody")]
    raw_body: Option<String>,
    request: Option<Value>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

#[tokio::test]
async fn account_policy_docs_name_both_guard_refusals() {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("greennode-iam-guard-docs-{}", std::process::id()));
    let server = Server::start(vec![]);
    let (status, _, _) = invoke(&["gen-docs", dir.to_str().unwrap()], &server, BEARER).await;
    assert_eq!(status, ExitCode::SUCCESS);
    let docs = std::fs::read_to_string(dir.join("CLI-IAM.md")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    for operation in [
        "attach-service-account-policy",
        "detach-service-account-policy",
    ] {
        let section = docs
            .split(&format!("## {operation}\n"))
            .nth(1)
            .unwrap()
            .split("\n## ")
            .next()
            .unwrap();
        assert!(section.contains("error code SelfChange"));
        assert!(section.contains("PrivilegedChange when the policy grants an IAM write action"));
    }
}

#[tokio::test]
async fn writes_match_go_routes_exit_codes_and_output() {
    check_go_goldens("writes", |case| {
        !matches!(
            case,
            "create-group-invalid-path-id"
                | "create-group-redirect"
                | "create-group-malformed-confirmation"
        )
    })
    .await;
}

#[tokio::test]
async fn create_group_retains_go_redirect_status() {
    check_go_goldens("writes", |case| case == "create-group-redirect").await;
}

#[tokio::test]
async fn create_group_malformed_confirmation_matches_go() {
    check_go_goldens("writes", |case| {
        case == "create-group-malformed-confirmation"
    })
    .await;
}

#[tokio::test]
async fn create_group_path_invalid_id_recovery_matches_go() {
    check_go_goldens("writes", |case| case == "create-group-invalid-path-id").await;
}

#[tokio::test]
async fn policy_writes_match_go_routes_exit_codes_and_output() {
    check_go_goldens("policy-writes", |_| true).await;
}

async fn check_go_goldens(dir: &str, select: impl Fn(&str) -> bool) {
    let cases: Vec<Case> = serde_json::from_slice(&fixture(&format!("{dir}/cases.json"))).unwrap();
    for case in cases.into_iter().filter(|case| select(&case.name)) {
        let formats: &[&str] = if case.exit == 0 {
            &["json", "table", "text"]
        } else {
            &["json"]
        };
        for format in formats {
            let server = Server::start(
                case.replies
                    .iter()
                    .map(|reply| {
                        let body = if reply.status == 204 {
                            Vec::new()
                        } else if let Some(raw_body) = &reply.raw_body {
                            raw_body.as_bytes().to_vec()
                        } else {
                            serde_json::to_vec(&reply.body).unwrap()
                        };
                        let mut reply_response = response(reply.status, body);
                        if let Response::Http { headers, .. } = &mut reply_response {
                            headers.extend(reply.headers.clone());
                        }
                        reply_response
                    })
                    .collect(),
            );
            let mut args = vec!["--output", format, "iam"];
            args.extend(case.args.iter().map(String::as_str));
            let (exit, stdout, stderr) = invoke(&args, &server, BEARER).await;
            assert_eq!(
                exit,
                ExitCode::from(case.exit),
                "{} {format}: {}",
                case.name,
                String::from_utf8_lossy(&stderr)
            );
            assert_eq!(
                String::from_utf8(stdout).unwrap(),
                String::from_utf8(fixture(&format!("{dir}/{}.{format}.golden", case.name)))
                    .unwrap(),
                "{} {format}",
                case.name
            );
            if case.exit == 0 {
                assert!(stderr.is_empty());
            } else {
                assert_eq!(
                    String::from_utf8(stderr).unwrap(),
                    String::from_utf8(fixture(&format!("{dir}/{}.stderr.golden", case.name)))
                        .unwrap(),
                    "{}",
                    case.name
                );
            }
            let heads = server.heads();
            assert_eq!(heads.len(), case.replies.len(), "{}", case.name);
            for ((head, body), reply) in heads.iter().zip(server.bodies()).zip(&case.replies) {
                let product = if reply.route.starts_with("/accounts-api/") {
                    "dashboard"
                } else {
                    "iam"
                };
                assert!(head.starts_with(
                    format!("{} /{product}{} ", reply.method, reply.route).as_bytes()
                ));
                if matches!(
                    case.name.as_str(),
                    "attach-service-account-policy" | "detach-service-account-policy"
                ) && matches!(reply.method.as_str(), "POST" | "DELETE")
                {
                    assert!(body.is_empty());
                }
                if let Some(expected) = &reply.request {
                    assert!(serde_json::from_slice::<Value>(&body).unwrap() == *expected);
                }
            }
        }
    }
}

#[tokio::test]
async fn group_write_guards_refuse_before_requests() {
    let server = Server::start(vec![]);
    for (args, expected) in [
        (
            &["iam", "delete-group", "--group-id", "group-1"][..],
            "InvalidUsage",
        ),
        (
            &[
                "--read-only",
                "iam",
                "delete-group",
                "--group-id",
                "group-1",
                "--yes",
            ][..],
            "ReadOnly",
        ),
        (
            &["--read-only", "iam", "create-group", "--name", "team"][..],
            "ReadOnly",
        ),
        (
            &[
                "--read-only",
                "iam",
                "update-group",
                "--group-id",
                "group-1",
            ][..],
            "ReadOnly",
        ),
    ] {
        let (exit, stdout, stderr) = invoke(args, &server, BEARER).await;
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert!(String::from_utf8_lossy(&stderr).contains(expected));
    }
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn policy_document_file_overrides_json_after_local_guards() {
    let dir = std::env::temp_dir().join(format!("greennode-policy-doc-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    struct RemoveDir(std::path::PathBuf);
    impl Drop for RemoveDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = RemoveDir(dir);
    let path = dir.0.join("policy.json");
    std::fs::write(&path, r#"{"Statementſ":[{"Effect":"allow","Actions":["iam:ListActions"],"Resources":["*"],"Condition":{"equals":{"\uD800":"\uD800"}}}]}"#).unwrap();
    let server = Server::start(vec![
        response(200, br#"{"userId":"usr-1","userType":"iam-user"}"#.to_vec()),
        response(
            200,
            br#"[{"action":"CreatePolicy","label":"Write"}]"#.to_vec(),
        ),
        response(201, br#"{"id":"pol-1"}"#.to_vec()),
        response(200, br#"{"id":"pol-1"}"#.to_vec()),
    ]);
    let path = path.to_str().unwrap();
    let args = [
        "iam",
        "create-policy",
        "--name",
        "reader",
        "--document-file",
        path,
        "--cli-input-json",
        r#"{"Statements":[{"Effect":"allow","Actions":["iam:*"],"Resources":["*"]}]}"#,
    ];
    let (exit, _, stderr) = invoke(&args, &server, BEARER).await;
    assert_eq!(
        exit,
        ExitCode::SUCCESS,
        "{}",
        String::from_utf8_lossy(&stderr)
    );
    let bod = server.bodies();
    assert!(
        serde_json::from_slice::<Value>(&bod[2]).unwrap()
            == serde_json::json!({
                "name":"reader", "description":"", "statements":[{"effect":"allow", "actions":["iam:ListActions"], "resources":["*"], "condition":{"equals":{"�":"�"}}}]
            })
    );

    let server = Server::start(vec![]);
    let invalid = async || {
        let (exit, stdout, stderr) = invoke(&args[..6], &server, BEARER).await;
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert!(String::from_utf8_lossy(&stderr).contains(
            "--document-file must name a readable file containing a valid policy JSON document"
        ));
        assert_eq!(server.requests(), 0);
    };
    for malformed in [
        r#"{"Statement":[]}"#,
        r#"{"statements":false,"Statements":[]}"#,
        r#"{"statements":[],"Statementſ":[{"Effect":"allow","Actions":["iam:ListActions"],"Resources":["*"]}]}"#,
        r#"{"statements":[]}{}"#,
    ] {
        std::fs::write(path, malformed).unwrap();
        invalid().await;
    }
    std::fs::remove_file(path).unwrap();
    #[cfg(unix)]
    {
        assert!(
            std::process::Command::new("mkfifo")
                .arg(path)
                .status()
                .unwrap()
                .success()
        );
        let (exit, stdout, stderr) = invoke(&args[..6], &server, BEARER).await;
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert_eq!(stderr, b"{\"error\":{\"code\":\"InvalidUsage\",\"message\":\"--document-file must name a regular file\"}}\n");
        assert_eq!(server.requests(), 0);
        let (exit, _, stderr) = invoke(
            &[
                "--read-only",
                "iam",
                "create-policy",
                "--name",
                "reader",
                "--document-file",
                path,
            ],
            &server,
            BEARER,
        )
        .await;
        assert_eq!(exit, ExitCode::from(2));
        assert!(String::from_utf8_lossy(&stderr).contains("ReadOnly"));
    }
}

#[tokio::test]
async fn oversized_policy_document_reports_size_limit() {
    let path = std::env::temp_dir().join(format!(
        "greennode-policy-oversized-{}.json",
        getrandom::u64().unwrap()
    ));
    let mut document =
        br#"{"statements":[{"effect":"allow","actions":["iam:ListActions"],"resources":["*"]}]}"#
            .to_vec();
    document.resize((64 << 10) + 1, b' ');
    std::fs::write(&path, document).unwrap();
    let server = Server::start(vec![]);
    let path_str = path.to_str().unwrap();
    let mut results = Vec::new();
    for args in [
        vec![
            "iam",
            "create-policy",
            "--name",
            "reader",
            "--document-file",
            path_str,
        ],
        vec![
            "iam",
            "update-policy",
            "--policy-id",
            "policy-1",
            "--document-file",
            path_str,
            "--yes",
        ],
    ] {
        results.push(invoke(&args, &server, BEARER).await);
    }
    std::fs::remove_file(path).unwrap();
    for (exit, stdout, stderr) in results {
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert_eq!(stderr, b"{\"error\":{\"code\":\"InvalidUsage\",\"message\":\"--document-file file exceeds 65536 bytes\"}}\n");
        assert_eq!(server.requests(), 0);
    }
}

#[tokio::test]
async fn policy_document_file_refuses_escaped_duplicate_condition_keys() {
    let path = std::env::temp_dir().join(format!(
        "greennode-policy-duplicate-{}.json",
        getrandom::u64().unwrap()
    ));
    let document = r#"{"statements":[{"effect":"allow","actions":["iam:ListActions"],"resources":["*"],"condition":{"equals":{"region":"first","regi\u006fn":"last"}}}]}"#;
    std::fs::write(&path, document).unwrap();
    let server = Server::start(vec![]);
    let (exit, stdout, stderr) = invoke(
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
    )
    .await;
    std::fs::remove_file(&path).unwrap();
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        include_bytes!("../fixtures/iam/policy-writes/policy-duplicate-document.stderr.golden")
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn policy_create_refuses_duplicate_top_level_keys_even_with_a_flag_override() {
    let server = Server::start(vec![]);
    let (exit, stdout, stderr) = invoke(
        &[
            "iam",
            "create-policy",
            "--name",
            "reader",
            "--cli-input-json",
            r#"{"Name":"earlier","N\u0061me":"later","Statements":[]}"#,
        ],
        &server,
        BEARER,
    )
    .await;
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        include_bytes!("../fixtures/iam/policy-writes/policy-duplicate-escaped.stderr.golden")
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn policy_document_flag_has_no_typed_json_field() {
    let server = Server::start(vec![]);
    for json in [
        r#"{"DocumentFile":null,"documentFile":null,"Name":"a","Name":"b"}"#,
        r#"{"DocumentFile":null,"DocumentFile":null}"#,
    ] {
        let (exit, stdout, stderr) = invoke(
            &["iam", "create-policy", "--cli-input-json", json],
            &server,
            BEARER,
        )
        .await;
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert_eq!(
            stderr,
            include_bytes!(
                "../fixtures/iam/policy-writes/policy-duplicate-flag-only.stderr.golden"
            )
        );
    }
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn policy_create_refuses_folded_top_level_fields() {
    let server = Server::start(vec![]);
    let (exit, stdout, stderr) = invoke(
        &[
            "iam",
            "create-policy",
            "--cli-input-json",
            r#"{"Name":"reader","name":"reader","Statements":[]}"#,
        ],
        &server,
        BEARER,
    )
    .await;
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        include_bytes!("../fixtures/iam/policy-writes/policy-duplicate-folded.stderr.golden")
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn policy_create_reports_the_first_nested_duplicate_in_source_order() {
    for (json, expected) in [
        (
            r#"{"Name":"reader","Statements":[{"Effect":"deny","effect":"allow","actions":["iam:ListActions"],"resources":["*"]}]}"#,
            include_bytes!(
                "../fixtures/iam/policy-writes/policy-duplicate-folded-statement.stderr.golden"
            ),
        ),
        (
            r#"{"Name":"reader","Statements":[{"Effect":"deny","effect":"allow","actions":["iam:ListActions"],"actions":["iam:ListActions"],"resources":["*"]}]}"#,
            include_bytes!(
                "../fixtures/iam/policy-writes/policy-duplicate-folded-statement-first.stderr.golden"
            ),
        ),
        (
            r#"{"Name":"reader","Statements":[{"Effect":false},{"Effect":"deny","effect":"allow"}]}"#,
            include_bytes!(
                "../fixtures/iam/policy-writes/policy-duplicate-folded-statement-first.stderr.golden"
            ),
        ),
    ] {
        let server = Server::start(vec![]);
        let (exit, stdout, stderr) = invoke(
            &["iam", "create-policy", "--cli-input-json", json],
            &server,
            BEARER,
        )
        .await;
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert_eq!(stderr, expected.as_slice());
        assert_eq!(server.requests(), 0);
    }
}

#[tokio::test]
async fn policy_document_file_reports_folded_statement_before_later_exact_key() {
    let path = std::env::temp_dir().join(format!(
        "greennode-policy-folded-{}.json",
        getrandom::u64().unwrap()
    ));
    let document = r#"{"statements":[{"Effect":"deny","effect":"allow","actions":["iam:ListActions"],"actions":["iam:ListActions"],"resources":["*"]}]}"#;
    std::fs::write(&path, document).unwrap();
    let server = Server::start(vec![]);
    let (exit, stdout, stderr) = invoke(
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
    )
    .await;
    std::fs::remove_file(&path).unwrap();
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        include_bytes!(
            "../fixtures/iam/policy-writes/policy-duplicate-folded-document.stderr.golden"
        )
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn policy_create_refuses_duplicate_condition_keys_through_arrays() {
    let path = std::env::temp_dir().join(format!(
        "greennode-policy-condition-{}.json",
        getrandom::u64().unwrap()
    ));
    let json = r#"{"Name":"reader","Statements":[{"effect":"allow","actions":["iam:ListActions"],"resources":["*"],"condition":{"equals":{"values":[{"region":"first","region":"last"}]}}}]}"#;
    std::fs::write(&path, json).unwrap();
    let file = format!("file://{}", path.display());
    let server = Server::start(vec![]);
    let (exit, stdout, stderr) = invoke(
        &["iam", "create-policy", "--cli-input-json", &file],
        &server,
        BEARER,
    )
    .await;
    std::fs::remove_file(&path).unwrap();
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert_eq!(
        stderr,
        include_bytes!(
            "../fixtures/iam/policy-writes/policy-duplicate-condition-array.stderr.golden"
        )
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn policy_create_preserves_case_distinct_condition_keys() {
    let server = Server::start(vec![
        response(200, br#"{"userId":"usr-1","userType":"iam-user"}"#.to_vec()),
        response(
            200,
            br#"[{"action":"CreatePolicy","label":"Write"}]"#.to_vec(),
        ),
        response(201, br#"{"id":"pol-1"}"#.to_vec()),
        response(200, br#"{"id":"pol-1"}"#.to_vec()),
    ]);
    let (exit, _, stderr) = invoke(&["iam", "create-policy", "--cli-input-json", r#"{"Name":"reader","Statements":[{"effect":"allow","actions":["iam:ListActions"],"resources":["*"],"condition":{"equals":{"region":"lower","Region":"upper"}}}]}"#], &server, BEARER).await;
    assert_eq!(exit, ExitCode::SUCCESS);
    assert!(stderr.is_empty());
    assert_eq!(server.requests(), 4);
    let body: Value = serde_json::from_slice(&server.bodies()[2]).unwrap();
    assert!(
        body["statements"][0]["condition"]
            == serde_json::json!({"equals":{"region":"lower","Region":"upper"}})
    );
}

#[tokio::test]
async fn policy_create_refuses_repeated_statement_actions() {
    assert_invalid_policy_json(r#"{"Name":"reader","Statements":[{"effect":"allow","actions":["iam:ListActions"],"Actionſ":["iam:ListActions"],"resources":["*"]}]}"#).await;
}

#[tokio::test]
async fn policy_create_refuses_repeated_statement_conditions() {
    assert_invalid_policy_json(r#"{"Name":"reader","Statements":[{"effect":"allow","actions":["iam:ListActions"],"resources":["*"],"condition":{"equals":{"tenant":"first"}},"Condition":{"equals":{"tenant":"last"}}}]}"#).await;
}

async fn assert_invalid_policy_json(json: &str) {
    let server = Server::start(vec![]);
    let (exit, stdout, stderr) = invoke(
        &["iam", "create-policy", "--cli-input-json", json],
        &server,
        BEARER,
    )
    .await;
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    let error: Value = serde_json::from_slice(&stderr).unwrap();
    assert!(
        error["error"]["code"] == "InvalidUsage",
        "wrong policy error"
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn policy_create_refuses_type_error_before_last_statement_member() {
    assert_invalid_policy_json(r#"{"Name":"reader","Statements":[{"effect":false,"Effect":"allow","actions":["iam:ListActions"],"resources":["*"]}]}"#).await;
}

#[tokio::test]
async fn truncated_policy_create_rejection_is_uncertain() {
    let server = Server::start(vec![
        response(200, br#"{"userId":"usr-1","userType":"iam-user"}"#.to_vec()),
        response(
            200,
            br#"[{"action":"CreatePolicy","label":"Write"}]"#.to_vec(),
        ),
        Response::Http {
            status: "404 Not Found".into(),
            headers: vec![("Content-Length".into(), "20".into())],
            body: b"{}".to_vec(),
        },
    ]);
    let args = [
        "iam",
        "create-policy",
        "--cli-input-json",
        r#"{"Name":"reader","Statements":[{"Effect":"allow","Actions":["iam:ListActions"],"Resources":["*"]}]}"#,
    ];
    let (exit, stdout, stderr) = invoke(&args, &server, BEARER).await;
    assert_eq!(exit, ExitCode::from(1));
    assert!(stdout.is_empty());
    let error: Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(error["error"]["code"], "RequestFailed");
    assert!(error["error"]["status"].is_null());
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("check with list-policies --name before creating it again")
    );
    assert_eq!(server.requests(), 3);

    let server = Server::start(vec![
        response(200, br#"{"userId":"usr-1","userType":"iam-user"}"#.to_vec()),
        response(
            200,
            br#"[{"action":"CreatePolicy","label":"Write"}]"#.to_vec(),
        ),
        response(404, b"{}".to_vec()),
    ]);
    let (exit, stdout, stderr) = invoke(&args, &server, BEARER).await;
    assert_eq!(exit, ExitCode::from(4));
    assert!(stdout.is_empty());
    let error: Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(error["error"]["code"], "NotFound");
    assert_eq!(error["error"]["status"], 404);
    assert_eq!(error["error"]["message"], "Not Found");
    assert_eq!(server.requests(), 3);
}
