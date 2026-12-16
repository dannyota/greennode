use super::*;

struct TestDirectory(std::path::PathBuf);

impl TestDirectory {
    fn new() -> Self {
        use std::os::unix::fs::DirBuilderExt;

        let nonce = getrandom::u64().unwrap();
        let path = std::env::temp_dir().join(format!("greennode-test-storage-{nonce:016x}"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Self(path)
    }

    fn join(&self, name: impl AsRef<std::path::Path>) -> std::path::PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const WRITE_REGIONS: &str = r#"{"code":200,"success":true,"datas":[{"regionId":"region-han","regionName":"HAN02","status":1,"backendType":"ceph"},{"regionId":"region-hcm","regionName":"HCM04","status":1,"backendType":"ceph"}]}"#;
const PROJECT: &str = r#"{"projectId":"new-1","projectName":"backups","regionId":"region-hcm","regionName":"HCM04","status":1,"totalQuota":30,"projectType":1,"purchaseTypeId":4,"enableAutoRenew":false,"autoRenewPeriod":0}"#;
const OK: &str = r#"{"success":true}"#;
const EMPTY: &str = r#"{"success":true,"datas":[]}"#;
const KEY: &str = r#"{"code":200,"success":true,"data":{"userKeyId":"key-1","accessKey":"access-1","secretKey":"toy-issued-secret"}}"#;
const PRINCIPAL: &str = r#"{"code":200,"success":true,"data":{"subUserId":"acct-user:sa-app"}}"#;

macro_rules! expected {
    ($op:literal) => {
        [
            include_str!(concat!("../fixtures/storage/", $op, ".json.golden")),
            include_str!(concat!("../fixtures/storage/", $op, ".table.golden")),
            include_str!(concat!("../fixtures/storage/", $op, ".text.golden")),
        ]
    };
}

#[test]
fn storage_mutation_outputs_match_go() {
    let current = format!(r#"{{"success":true,"datas":[{PROJECT}]}}"#);
    let order = format!(r#"{{"success":true,"data":{PROJECT}}}"#);
    let mut create = vec![WRITE_REGIONS, PROJECT_TYPES, PURCHASE_TYPES];
    create.extend(CATALOG_CONFIG);
    create.extend([EMPTY, GOLD_QUOTE, &order, &current]);
    let cases = [
        (
            "create-project",
            create.as_slice(),
            &[
                "--name",
                "backups",
                "--type",
                "Gold",
                "--quota-gb",
                "30",
                "--max-price",
                "30000",
            ][..],
            expected!("create-project"),
        ),
        (
            "delete-project",
            &[WRITE_REGIONS, &current, EMPTY, OK][..],
            &["--project-id", "new-1", "--yes", "--no-wait"][..],
            expected!("delete-project"),
        ),
        (
            "attach-s3-key",
            &[WRITE_REGIONS, OK][..],
            &[
                "--project-id",
                "proj-s1",
                "--yes",
                "--user-key-id",
                "key-1",
                "--service-account-id",
                "sa-1",
            ][..],
            expected!("attach-s3-key"),
        ),
        (
            "detach-s3-key",
            &[WRITE_REGIONS, OK][..],
            &["--project-id", "proj-s1", "--yes", "--user-key-id", "key-1"][..],
            expected!("detach-s3-key"),
        ),
        (
            "delete-s3-key",
            &[WRITE_REGIONS, OK][..],
            &["--project-id", "proj-s1", "--yes", "--user-key-id", "key-1"][..],
            expected!("delete-s3-key"),
        ),
        (
            "ensure-service-account-principal",
            &[WRITE_REGIONS, PRINCIPAL][..],
            &["--project-id", "proj-s1", "--service-account-id", "sa-1"][..],
            expected!("ensure-service-account-principal"),
        ),
    ];
    for (op, replies, flags, expected) in cases {
        for (format, expected) in ["json", "table", "text"].into_iter().zip(expected) {
            let server = Server::start(replies.iter().copied().map(response).collect());
            let mut args = vec!["--output", format, "storage", op];
            args.extend(flags);
            let (exit, stdout, stderr) = run(&args, &server);
            assert_eq!(exit, ExitCode::SUCCESS, "{op}/{format}");
            assert!(stderr.is_empty(), "{op}/{format}");
            assert!(stdout == expected.as_bytes(), "{op}/{format} differs");
            assert_eq!(server.requests(), replies.len());
        }
    }
}

#[test]
fn created_s3_key_attaches_before_secret_delivery_and_displays_go_projection() {
    let dir = TestDirectory::new();
    for (format, expected) in ["json", "table", "text"]
        .into_iter()
        .zip(expected!("create-s3-key"))
    {
        let path = dir.join(format!("key-material-{format}"));
        let path_text = path.to_str().unwrap();
        let server = Server::start(vec![response(WRITE_REGIONS), response(KEY), response(OK)]);
        let (exit, stdout, stderr) = run(
            &[
                "--output",
                format,
                "--project-id",
                "proj-s1",
                "storage",
                "create-s3-key",
                "--secret-file",
                path_text,
                "--service-account-id",
                "sa-1",
            ],
            &server,
        );
        assert_eq!(exit, ExitCode::SUCCESS, "{format}");
        assert!(stderr.is_empty());
        let stdout = std::str::from_utf8(&stdout)
            .unwrap()
            .replace(path_text, "key-material");
        assert!(!stdout.contains("toy-issued-secret"));
        let stdout = if format == "table" {
            let added = path_text.len() - "key-material".len();
            stdout
                .lines()
                .map(|line| {
                    if line.starts_with('+') {
                        let mut cells = line.split('+').collect::<Vec<_>>();
                        let cell = &mut cells[5];
                        *cell = &cell[..cell.len() - added];
                        cells.join("+")
                    } else if line.contains("SecretFile") {
                        line.replacen(&format!("SecretFile{}", " ".repeat(added)), "SecretFile", 1)
                    } else {
                        line.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n"
        } else {
            stdout
        };
        assert!(
            stdout.as_bytes() == expected.as_bytes(),
            "{format} differs from Go"
        );
        assert!(std::fs::read(&path).unwrap() == b"[default]\naws_access_key_id = access-1\naws_secret_access_key = toy-issued-secret\n");
        assert!(server.heads()[2].starts_with(b"PUT /internal/v1/users/s3_keys/key-1/attach "));
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
fn storage_destructive_writes_and_read_only_fail_before_request() {
    let server = Server::start(Vec::new());
    for prefix in [vec![], vec!["--yes", "--read-only"]] {
        let mut args = prefix;
        args.extend([
            "--project-id",
            "proj-s1",
            "storage",
            "delete-s3-key",
            "--user-key-id",
            "key-1",
        ]);
        let (exit, stdout, _) = run(&args, &server);
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
    }
    assert_eq!(server.requests(), 0);
}

#[test]
fn failed_attachment_cleans_up_without_writing_a_secret_file() {
    let dir = TestDirectory::new();
    let path = dir.join("credentials");
    assert!(!path.exists());
    let server = Server::start(vec![
        response(WRITE_REGIONS),
        response(KEY),
        response(r#"{"code":114,"success":false,"errorMsg":"refused"}"#),
        response(OK),
    ]);
    let (exit, out, err) = run(
        &[
            "--project-id",
            "proj-s1",
            "storage",
            "create-s3-key",
            "--secret-file",
            path.to_str().unwrap(),
            "--service-account-id",
            "sa-1",
        ],
        &server,
    );
    assert_eq!(exit, ExitCode::from(1));
    assert!(out.is_empty());
    assert!(!path.exists());
    assert!(server.heads()[3].starts_with(b"DELETE /internal/v1/users/s3_keys/key-1 "));
    let err = std::str::from_utf8(&err).unwrap();
    assert!(err.contains("the key was deleted and no file was written"));
    assert!(!err.contains("toy-issued-secret"));
}

#[test]
fn unconfirmed_s3_key_delivers_only_the_raw_secret_when_no_attachment_is_requested() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TestDirectory::new();
    let path = dir.join("credentials");
    assert!(!path.exists());
    let response_body = KEY.replace(
        "\"accessKey\":",
        "\"unknown\":\"toy-storage-token\",\"accessKey\":",
    );
    for (account, message) in [
        (
            false,
            "S3 key creation is unconfirmed. The secret was saved to --secret-file. The file cannot be used as AWS credentials. Reconcile with list-s3-keys.",
        ),
        (
            true,
            "S3 key creation is unconfirmed. Attachment could not be confirmed and no secret file was written. Reconcile with list-s3-keys.",
        ),
    ] {
        let server = Server::start(vec![response(WRITE_REGIONS), response(&response_body)]);
        let mut args = vec![
            "--project-id",
            "proj-s1",
            "storage",
            "create-s3-key",
            "--secret-file",
            path.to_str().unwrap(),
        ];
        if account {
            args.extend(["--service-account-id", "sa-1"]);
        }
        let (exit, stdout, stderr) = run(&args, &server);
        let file = std::fs::read(&path).ok();
        let mode = std::fs::metadata(&path)
            .ok()
            .map(|meta| meta.permissions().mode() & 0o777);
        if file.is_some() {
            std::fs::remove_file(&path).unwrap();
        }
        assert_eq!(exit, ExitCode::from(1));
        assert!(stdout.is_empty());
        assert!(
            stderr
                == format!("{{\"error\":{{\"code\":\"NotSettled\",\"message\":\"{message}\"}}}}\n")
                    .as_bytes(),
            "unexpected private-delivery diagnostic"
        );
        assert!(
            !stderr
                .windows(b"access-1".len())
                .any(|bytes| bytes == b"access-1")
        );
        assert!(
            !stderr
                .windows(b"key-1".len())
                .any(|bytes| bytes == b"key-1")
        );
        if account {
            assert!(file.is_none());
            assert_eq!(mode, None);
        } else {
            assert!(file.as_deref() == Some(b"toy-issued-secret\n"));
            assert_eq!(mode, Some(0o600));
        }
        assert_eq!(server.requests(), 2);
    }
}

#[test]
fn key_creation_rejects_file_and_attachment_operands_from_json() {
    let dir = TestDirectory::new();
    let path = dir.join("credentials");
    let path = path.to_str().unwrap();
    for (input, flag) in [
        (serde_json::json!({"SecretFile":path}).to_string(), false),
        (r#"{"":"sa-1"}"#.into(), true),
        (r#"{"ServiceAccountID":"sa-1"}"#.into(), true),
    ] {
        let server = Server::start(vec![response(WRITE_REGIONS), response(KEY), response(OK)]);
        let mut args = vec![
            "--project-id",
            "proj-s1",
            "storage",
            "create-s3-key",
            "--cli-input-json",
            &input,
        ];
        if flag {
            args.extend(["--secret-file", path]);
        }
        let (exit, _, stderr) = run(&args, &server);
        assert!(
            !std::path::Path::new(path).exists(),
            "JSON operands authorized a credential file"
        );
        assert_eq!(exit, ExitCode::from(2));
        assert!(
            std::str::from_utf8(&stderr)
                .unwrap()
                .contains("--cli-input-json: unknown field")
        );
        assert_eq!(server.requests(), 0);
    }
}

#[test]
fn refused_key_create_withholds_an_ambiguous_secret_from_stderr() {
    let dir = TestDirectory::new();
    let path = dir.join("credentials");
    let marker = "toy-ambiguous-credential";
    let body = format!(
        r#"{{"success":false,"code":112,"errorMsg":"{marker}","data":{{"SecretKey":"{marker}"}}}}"#
    );
    let server = Server::start(vec![response(WRITE_REGIONS), response(&body)]);
    let (exit, stdout, stderr) = run(
        &[
            "--project-id",
            "proj-s1",
            "storage",
            "create-s3-key",
            "--secret-file",
            path.to_str().unwrap(),
        ],
        &server,
    );
    assert_eq!(exit, ExitCode::from(1));
    assert!(stdout.is_empty());
    assert!(!path.exists());
    assert!(
        !std::str::from_utf8(&stderr).unwrap().contains(marker),
        "issued value appeared on stderr"
    );
    assert_eq!(server.requests(), 2);
}

#[test]
fn bucket_policy_file_guard_precedes_read_only() {
    let home = TestDirectory::new();
    let reference = format!("file://{}", home.join("missing.json").display());
    let server = Server::start(Vec::new());
    let (status, stdout, stderr) = run(
        &[
            "--read-only",
            "--project-id",
            "project-1",
            "storage",
            "put-bucket-policy",
            "--bucket",
            "bucket-a",
            "--policy",
            &reference,
        ],
        &server,
    );
    let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(status, ExitCode::from(2));
    assert_eq!(error["error"]["code"], "InvalidUsage");
    assert_eq!(error["error"]["message"], "--policy: cannot open file");
    assert!(stdout.is_empty());
    assert_eq!(server.requests(), 0);
}

#[test]
fn bucket_policy_reserved_key_is_invalid_inline_and_file() {
    let policy = r#"{"Statement":[{"Effect":"Allow","Principal":"user","Action":"read","Resource":"bucket"}]}"#.replacen(
        '{',
        r#"{"ordinary":1,"$serde_json::private::RawValue":0,"#,
        1,
    );
    let dir = TestDirectory::new();
    let path = dir.join("policy.json");
    std::fs::write(&path, &policy).unwrap();
    let file = format!("file://{}", path.display());
    for input in [&policy, &file] {
        let server = Server::start(Vec::new());
        let (status, stdout, stderr) = run(
            &[
                "--output",
                "json",
                "--project-id",
                "proj-s1",
                "storage",
                "put-bucket-policy",
                "--bucket",
                "bucket-a",
                "--policy",
                input,
            ],
            &server,
        );
        assert_eq!(status, ExitCode::from(2));
        assert!(stdout.is_empty());
        let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
        assert_eq!(error["error"]["code"], "InvalidUsage");
        assert_eq!(server.requests(), 0);
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_greennode"))
            .current_dir(&dir.0)
            .env_clear()
            .env("HOME", &dir.0)
            .env("USERPROFILE", &dir.0)
            .args([
                "--output",
                "json",
                "--project-id",
                "proj-s1",
                "storage",
                "put-bucket-policy",
                "--bucket",
                "bucket-a",
                "--policy",
                input,
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], "InvalidUsage");
    }
}
