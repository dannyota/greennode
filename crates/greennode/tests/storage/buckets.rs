use super::*;

const CREATE: &str = fixture!("create_bucket");
const CREATED: &str = fixture!("get_bucket_created");
const DELETE: &str = fixture!("delete_bucket");
const ENABLED: &str = fixture!("get_bucket_encryption_true");
const DISABLED: &str = fixture!("get_bucket_encryption_false");
const SET_ENCRYPTION: &str = fixture!("put_bucket_encryption");
const EMPTY: &str = r#"{"code":200,"success":true,"data":{"name":"bucket-a","count":0,"size":0}}"#;
const CORS: &str = r#"{"Rules":[{"AllowedOrigins":["https://app.example.com"],"AllowedMethods":["GET","PUT"],"AllowedHeaders":["*"],"MaxAgeSeconds":600}]}"#;
const POLICY: &str = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":{"AWS":["arn:aws:iam:::user/acct-user:sa-app"]},"Action":["s3:GetObject"],"Resource":["arn:aws:s3:::bucket-a/*"]}]}"#;
const PUBLIC: &str = r#"{"Statement":[{"Effect":"Allow","Principal":{"AWS":["a","*"]},"Action":"s3:GetObject","Resource":"arn:aws:s3:::bucket-a/*"}]}"#;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            "../../../greennode-sdk/tests/fixtures/storage/",
            $name,
            ".json"
        ))
    };
}
use fixture;

macro_rules! case {
    ($op:literal, $fixtures:expr, $args:expr, $expected:expr) => {
        (
            $op,
            &$fixtures,
            &$args,
            &$expected,
            [
                include_str!(concat!("../fixtures/storage/", $op, ".json.golden")),
                include_str!(concat!("../fixtures/storage/", $op, ".table.golden")),
                include_str!(concat!("../fixtures/storage/", $op, ".text.golden")),
            ],
        )
    };
}

type Call = (&'static str, &'static str, &'static str);

const DETAILS: &str = "/internal/v1/ceph/projects/proj-s1/bucket-a/details";
const BUCKET: &str = "/internal/v1/ceph/projects/proj-s1/buckets/bucket-a";
const CORS_ROUTE: &str = "/internal/v1/ceph/projects/proj-s1/buckets/bucket-a/cors";
const POLICY_ROUTE: &str = "/internal/v1/ceph/projects/proj-s1/buckets/bucket-a/policy";
const ENCRYPTION: &str = "/internal/v1/ceph/projects/proj-s1/buckets/bucket-a/encryption";
const VERSIONING: &str = "/internal/v1/ceph/projects/proj-s1/buckets/bucket-a/versioning";

type Case = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static [Call],
    [&'static str; 3],
);
const CASES: &[Case] = &[
    case!(
        "list-buckets",
        [fixture!("list_buckets")],
        [],
        [("GET", "/internal/v1/ceph/projects/proj-s1?limit=1000", "")]
    ),
    case!(
        "get-bucket",
        [fixture!("get_bucket")],
        [],
        [("GET", DETAILS, "")]
    ),
    case!(
        "create-bucket",
        [CREATE, SET_ENCRYPTION, ENABLED, CREATED],
        ["--encryption"],
        [
            ("POST", BUCKET, r#"{"status":"Disabled"}"#),
            ("PUT", ENCRYPTION, r#"{"enable":true}"#),
            ("GET", ENCRYPTION, ""),
            ("GET", DETAILS, ""),
        ]
    ),
    case!(
        "delete-bucket",
        [EMPTY, DELETE],
        ["--yes", "--no-wait"],
        [("GET", DETAILS, ""), ("DELETE", BUCKET, "")]
    ),
    case!(
        "get-bucket-cors",
        [fixture!("get_bucket_cors_exposed")],
        [],
        [("GET", CORS_ROUTE, "")]
    ),
    case!(
        "put-bucket-cors",
        [fixture!("put_bucket_cors")],
        ["--cli-input-json", CORS],
        [(
            "PUT",
            CORS_ROUTE,
            r#"[{"AllowedOrigins":["https://app.example.com"],"AllowedMethods":["GET","PUT"],"AllowedHeaders":["*"],"MaxAgeSeconds":600}]"#
        )]
    ),
    case!(
        "delete-bucket-cors",
        [fixture!("delete_bucket_cors")],
        [],
        [("DELETE", CORS_ROUTE, "")]
    ),
    case!(
        "get-bucket-policy",
        [fixture!("get_bucket_policy")],
        [],
        [("GET", POLICY_ROUTE, "")]
    ),
    case!(
        "put-bucket-policy",
        [fixture!("put_bucket_policy")],
        ["--policy", POLICY],
        [(
            "PUT",
            POLICY_ROUTE,
            r#"{"policy":"{\"Version\":\"2012-10-17\",\"Statement\":[{\"Effect\":\"Allow\",\"Principal\":{\"AWS\":[\"arn:aws:iam:::user/acct-user:sa-app\"]},\"Action\":[\"s3:GetObject\"],\"Resource\":[\"arn:aws:s3:::bucket-a/*\"]}]}"}"#
        )]
    ),
    case!(
        "delete-bucket-policy",
        [fixture!("delete_bucket_policy")],
        [],
        [("DELETE", POLICY_ROUTE, "")]
    ),
    case!(
        "get-bucket-encryption",
        [ENABLED],
        [],
        [("GET", ENCRYPTION, "")]
    ),
    case!(
        "put-bucket-encryption",
        [SET_ENCRYPTION, DISABLED],
        ["--enabled=false"],
        [
            ("PUT", ENCRYPTION, r#"{"enable":false}"#),
            ("GET", ENCRYPTION, "")
        ]
    ),
    case!(
        "get-bucket-versioning",
        [fixture!("get_bucket_versioning_enabled")],
        [],
        [("GET", VERSIONING, "")]
    ),
    case!(
        "put-bucket-versioning",
        [fixture!("put_bucket_versioning")],
        ["--enabled=false"],
        [("PUT", VERSIONING, r#"{"enable":false}"#)]
    ),
];

#[test]
fn bucket_commands_match_go_output_and_wire_requests() {
    for (operation, fixtures, extra, calls, goldens) in CASES {
        for (format, golden) in ["json", "table", "text"].into_iter().zip(*goldens) {
            let server = Server::start(
                std::iter::once(response(REGIONS))
                    .chain(fixtures.iter().map(|body| response(body)))
                    .collect(),
            );
            let (status, stdout, stderr) = run(&args(operation, format, extra), &server);
            assert_eq!(status, ExitCode::SUCCESS, "{operation}/{format}");
            assert!(stderr.is_empty(), "{operation}/{format}");
            assert!(
                stdout == golden.as_bytes(),
                "{operation}/{format} output differs"
            );
            assert_requests(&server, operation, calls);
        }
    }
}

fn args<'a>(operation: &'a str, format: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "--output",
        format,
        "--project-id",
        "proj-s1",
        "storage",
        operation,
    ];
    if operation != "list-buckets" {
        args.extend(["--bucket", "bucket-a"]);
    }
    args.extend_from_slice(extra);
    args
}

fn assert_requests(server: &Server, op: &str, calls: &[Call]) {
    assert_eq!(server.requests(), calls.len() + 1, "{op}");
    let heads = server.heads();
    let bodies = server.bodies();
    for ((head, body), &(method, path, payload)) in heads.iter().zip(&bodies).skip(1).zip(calls) {
        let head = std::str::from_utf8(head).unwrap();
        assert!(
            head.starts_with(&format!("{method} {path} HTTP/1.1\r\n")),
            "{op} method or path"
        );
        assert!(
            head.lines().any(|line| line == "region: region-id-2"),
            "{op} region"
        );
        assert!(
            head.lines().any(|line| line == "region_id: region-id-2"),
            "{op} region_id"
        );
        assert!(body == payload.as_bytes(), "{op} payload");
    }
}

#[test]
fn bucket_policy_consent_checks_every_statement_before_any_request() {
    for (policy, expected) in [
        (PUBLIC, "--yes"),
        (
            r#"{"Statement":[{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"*"},{"Effect":"Allow","Action":"s3:GetObject","Resource":"*"}]}"#,
            "Principal",
        ),
        (
            r#"{"Statement":[{"Effect":"Allow","Principal":{"AWS":"*","aws":"named"},"Action":"s3:GetObject","Resource":"*"}]}"#,
            "Principal",
        ),
    ] {
        let server = Server::start(Vec::new());
        let (status, stdout, stderr) = run(
            &args("put-bucket-policy", "json", &["--policy", policy]),
            &server,
        );
        assert_eq!(status, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert!(String::from_utf8_lossy(&stderr).contains(expected));
        assert_eq!(server.requests(), 0);
    }
}

#[test]
fn bucket_empty_setting_fallback_requires_clean_absence() {
    let absent = fixture!("error_envelope_not_found");
    for op in [
        "get-bucket-cors",
        "get-bucket-encryption",
        "get-bucket-policy",
        "get-bucket-versioning",
        "delete-bucket-cors",
        "delete-bucket-policy",
    ] {
        let server = Server::start(vec![response(REGIONS), response(""), response(absent)]);
        let (status, stdout, stderr) = run(&args(op, "json", &[]), &server);
        let document: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
        assert_eq!(status, ExitCode::from(4), "{op}");
        assert_eq!(document["error"]["code"], "NotFound", "{op}");
        assert!(stdout.is_empty(), "{op}");
        assert_eq!(server.requests(), 3, "{op}");
    }
    let server = Server::start(vec![
        response(REGIONS),
        response(""),
        response(fixture!("get_bucket")),
    ]);
    let (status, stdout, stderr) = run(&args("get-bucket-policy", "json", &[]), &server);
    let document: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(status, ExitCode::from(1));
    assert_eq!(document["error"]["code"], "EmptyResponse");
    assert!(stdout.is_empty());
    assert_eq!(server.requests(), 3);
}

#[test]
fn bucket_delete_refuses_unproved_emptiness() {
    for (detail, code) in [
        (r#"{"name":"bucket-a","count":1}"#, "BucketNotEmpty"),
        (r#"{"name":"bucket-a"}"#, "BucketNotEmpty"),
        (
            r#"{"name":"bucket-a","count":0,"usedCapacity":0.5}"#,
            "BucketNotEmpty",
        ),
        (
            r#"{"name":"bucket-a","count":1,"count":0}"#,
            "InvalidResponse",
        ),
        (r#"{"name":"bucket-a","Count":0}"#, "InvalidResponse"),
        (r#"{"name":"another-bucket","count":0}"#, "InvalidResponse"),
    ] {
        let body = format!(r#"{{"success":true,"data":{detail}}}"#);
        let server = Server::start(vec![response(REGIONS), response(&body)]);
        let (status, stdout, stderr) = run(
            &args("delete-bucket", "json", &["--yes", "--no-wait"]),
            &server,
        );
        let document: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
        assert_eq!(status, ExitCode::from(1));
        assert_eq!(document["error"]["code"], code);
        assert!(stdout.is_empty());
        assert_eq!(server.requests(), 2);
    }
}

#[test]
fn bucket_guard_refusals_and_unconfirmed_encryption() {
    for (op, extra, code) in [
        ("delete-bucket", &[][..], "InvalidUsage"),
        ("put-bucket-encryption", &[][..], "InvalidUsage"),
        ("put-bucket-versioning", &[][..], "InvalidUsage"),
        (
            "put-bucket-cors",
            &[
                "--cli-input-json",
                r#"{"Rules":[{"AllowedOrigins":["*.*"],"AllowedMethods":["GET"]}]}"#,
            ][..],
            "InvalidUsage",
        ),
        ("create-bucket", &["--read-only"][..], "ReadOnly"),
    ] {
        let server = Server::start(Vec::new());
        let (status, stdout, stderr) = run(&args(op, "json", extra), &server);
        let document: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
        assert_eq!(status, ExitCode::from(2), "{op}");
        assert_eq!(document["error"]["code"], code, "{op}");
        assert!(stdout.is_empty(), "{op}");
        assert_eq!(server.requests(), 0, "{op}");
    }
    let server = Server::start(vec![
        response(REGIONS),
        response(CREATE),
        response(SET_ENCRYPTION),
        response(DISABLED),
    ]);
    let (status, stdout, stderr) = run(&args("create-bucket", "json", &["--encryption"]), &server);
    let document: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(status, ExitCode::from(1));
    assert_eq!(document["error"]["code"], "BucketEncryptionIncomplete");
    assert!(stdout.is_empty());
    assert_eq!(server.requests(), 4);
}

fn response_status(status: &str, body: &str) -> Response {
    let Response::Http { headers, body, .. } = response(body) else {
        unreachable!();
    };
    Response::Http {
        status: status.into(),
        headers,
        body,
    }
}

#[test]
fn bucket_delete_unproved_404_exits_not_settled() {
    let reflected = "toy-bucket-404-reflection";
    let reflection = format!("{{\"message\":\"{reflected}\"}}");
    let server = Server::start(vec![
        response(REGIONS),
        response(EMPTY),
        response(DELETE),
        response_status("404 Not Found", &reflection),
    ]);
    let (status, stdout, stderr) = run_with_options(
        &args("delete-bucket", "json", &["--yes"]),
        &server,
        ConfigOptions::default().with_static_token(Secret::new(reflected)),
    );
    assert!(!String::from_utf8_lossy(&stderr).contains(reflected));
    assert!(stdout.is_empty());
    assert_eq!(status, ExitCode::from(1));
    let document: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert!(document["error"]["code"] == "NotSettled");
    assert!(
        document["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("do not send DELETE again"))
    );
    assert_eq!(server.requests(), 4);
}

const CORS_EMPTY_HEADERS: &str = r#"{"code":200,"success":true,"data":{"rules":[{"allowedOrigins":["*"],"allowedMethods":["GET"],"exposedHeaders":null}]}}"#;

#[test]
fn bucket_cors_empty_header_slices_are_arrays_in_output_and_queries() {
    for (extra, golden) in [
        (
            &[][..],
            include_bytes!("../fixtures/storage/get-bucket-cors-empty-headers.json.golden")
                .as_slice(),
        ),
        (
            &[
                "--query",
                "Rules[].{Allowed:length(AllowedHeaders),Exposed:length(ExposedHeaders)}",
            ][..],
            include_bytes!("../fixtures/storage/get-bucket-cors-empty-headers-query.json.golden")
                .as_slice(),
        ),
    ] {
        let server = Server::start(vec![response(REGIONS), response(CORS_EMPTY_HEADERS)]);
        let (status, stdout, stderr) = run(&args("get-bucket-cors", "json", extra), &server);
        assert_eq!(status, ExitCode::SUCCESS);
        assert!(stderr.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(golden)
        );
    }
}

#[test]
fn bucket_cors_ignores_a_nonboolean_expose_allowed_headers_on_read() {
    let body = CORS_EMPTY_HEADERS.replace(
        "\"exposedHeaders\":null",
        "\"exposedHeaders\":null,\"exposeAllowedHeaders\":42",
    );
    let server = Server::start(vec![response(REGIONS), response(&body)]);
    let (status, stdout, stderr) = run(&args("get-bucket-cors", "json", &[]), &server);
    assert_eq!(status, ExitCode::SUCCESS);
    assert!(stderr.is_empty());
    assert_eq!(
        stdout,
        include_bytes!("../fixtures/storage/get-bucket-cors-empty-headers.json.golden")
    );
}

#[test]
fn bucket_create_encryption_permission_failure_matches_go_stderr() {
    let server = Server::start(vec![
        response(REGIONS),
        response(CREATE),
        response_status("403 Forbidden", r#"{"message":"permission denied"}"#),
    ]);
    let (status, stdout, stderr) = run(&args("create-bucket", "json", &["--encryption"]), &server);
    assert_eq!(status, ExitCode::from(1));
    assert!(stdout.is_empty());
    assert_eq!(server.requests(), 3);
    assert_eq!(
        String::from_utf8_lossy(&stderr),
        include_str!("../fixtures/storage/create-bucket-encryption-forbidden.stderr.golden")
    );
}

#[test]
fn bucket_policy_member_spelling_matches_go_stderr() {
    let server = Server::start(Vec::new());
    let (status, stdout, stderr) = run(
        &args(
            "put-bucket-policy",
            "json",
            &["--policy", r#"{"ſtatement":[]}"#],
        ),
        &server,
    );
    assert_eq!(status, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert_eq!(server.requests(), 0);
    assert!(!String::from_utf8_lossy(&stderr).contains("ſtatement"));
    let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(error["error"]["code"], "InvalidUsage");
    assert_eq!(
        String::from_utf8_lossy(&stderr),
        include_str!("../fixtures/storage/put-bucket-policy-spelling.stderr.golden")
            .replace("vngcloud: invalid input", "greennode: invalid input")
    );
}

fn check_bucket_recovery(case: usize) {
    let (op, flags, replies, golden) = [
        (
            "create-bucket",
            &["--encryption"][..],
            vec![
                response(CREATE),
                response(SET_ENCRYPTION),
                response(DISABLED),
            ],
            include_bytes!("../fixtures/storage/create-bucket-encryption-mismatch.stderr.golden")
                .as_slice(),
        ),
        (
            "put-bucket-encryption",
            &["--enabled=true"][..],
            vec![
                response(SET_ENCRYPTION),
                response_status(
                    "500 Internal Server Error",
                    r#"{"message":"confirmation unavailable"}"#,
                ),
            ],
            include_bytes!(
                "../fixtures/storage/put-bucket-encryption-confirmation-failure.stderr.golden"
            )
            .as_slice(),
        ),
        (
            "delete-bucket",
            &["--yes"][..],
            vec![response_status(
                "403 Forbidden",
                r#"{"message":"bucket read forbidden"}"#,
            )],
            include_bytes!("../fixtures/storage/delete-bucket-guard-failure.stderr.golden")
                .as_slice(),
        ),
        (
            "create-bucket",
            &[][..],
            vec![response("{}")],
            include_bytes!("../fixtures/storage/create-bucket-empty-response.stderr.golden")
                .as_slice(),
        ),
        (
            "create-bucket",
            &[][..],
            vec![response_status(
                "502 Bad Gateway",
                r#"{"message":"create unavailable"}"#,
            )],
            include_bytes!("../fixtures/storage/create-bucket-server-error.stderr.golden")
                .as_slice(),
        ),
        (
            "create-bucket",
            &[][..],
            vec![
                response(CREATE),
                response_status("403 Forbidden", r#"{"message":"bucket read forbidden"}"#),
            ],
            include_bytes!("../fixtures/storage/create-bucket-readback-failure.stderr.golden")
                .as_slice(),
        ),
        (
            "delete-bucket",
            &["--yes"][..],
            vec![
                response(EMPTY),
                response_status("502 Bad Gateway", r#"{"message":"delete unavailable"}"#),
            ],
            include_bytes!("../fixtures/storage/delete-bucket-server-error.stderr.golden")
                .as_slice(),
        ),
        (
            "delete-bucket",
            &["--yes"][..],
            vec![response(r#"{"code":200,"success":true,"isNext":true,"data":{"name":"bucket-a","count":0,"size":0}}"#)],
            include_bytes!("../fixtures/storage/delete-bucket-guard-incomplete-pagination.stderr.golden").as_slice(),
        ),
    ]
    .into_iter()
    .nth(case)
    .unwrap();
    let requests = replies.len() + 1;
    let server = Server::start(std::iter::once(response(REGIONS)).chain(replies).collect());
    let (status, stdout, stderr) = run(&args(op, "json", flags), &server);
    assert_eq!(status, ExitCode::from(1), "{op}");
    assert!(stdout.is_empty(), "{op}");
    assert_eq!(
        String::from_utf8_lossy(&stderr),
        String::from_utf8_lossy(golden),
        "{op}"
    );
    assert_eq!(server.requests(), requests, "{op}");
}

#[test]
fn create_bucket_encryption_mismatch_matches_go() {
    check_bucket_recovery(0);
}

#[test]
fn put_bucket_encryption_confirmation_failure_matches_go() {
    check_bucket_recovery(1);
}

#[test]
fn delete_bucket_guard_failure_matches_go() {
    check_bucket_recovery(2);
}

#[test]
fn create_bucket_empty_response_matches_go() {
    check_bucket_recovery(3);
}

#[test]
fn create_bucket_server_error_matches_go() {
    check_bucket_recovery(4);
}

#[test]
fn create_bucket_readback_failure_matches_go() {
    check_bucket_recovery(5);
}

#[test]
fn delete_bucket_server_error_matches_go() {
    check_bucket_recovery(6);
}

#[test]
fn delete_bucket_guard_incomplete_pagination_matches_go() {
    check_bucket_recovery(7);
}

#[test]
fn create_bucket_refused_redirect_keeps_recovery_without_status() {
    let server = Server::start(vec![
        response(REGIONS),
        Response::Raw(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /redirected\r\nContent-Length: 0\r\n\r\n".to_vec()),
    ]);
    let (status, stdout, stderr) = run(&args("create-bucket", "json", &[]), &server);
    let diagnostic: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(status, ExitCode::from(1));
    assert!(stdout.is_empty());
    assert!(diagnostic["error"].get("status").is_none());
    assert!(
        diagnostic["error"]["message"]
            .as_str()
            .unwrap()
            .contains("the bucket may exist, check with GetBucket")
    );
    assert_eq!(server.requests(), 2);
}

#[test]
fn bucket_encryption_help_explains_upload_and_copy_behavior() {
    for (op, phrases) in [
        (
            "create-bucket",
            &["existing bucket", "does not disable"][..],
        ),
        (
            "put-bucket-encryption",
            &[
                "S3 copy of an encrypted object fails with 501 `NotImplemented`",
                "copy, move, and rename do not work for encrypted data",
                "`HAN02` is unverified",
            ][..],
        ),
    ] {
        let server = Server::start(Vec::new());
        let (status, stdout, stderr) = run(&["storage", op, "--help"], &server);
        let stdout = String::from_utf8(stdout).unwrap();
        assert_eq!(status, ExitCode::SUCCESS);
        assert!(stderr.is_empty());
        for phrase in phrases.iter().copied().chain([
            "Encryption applies to uploads only",
            "objects stored before enabling stay unencrypted",
            "objects written while enabled stay encrypted after disabling",
        ]) {
            assert!(stdout.contains(phrase), "{op}: missing {phrase}");
        }
        assert_eq!(server.requests(), 0);
    }
}

#[path = "bucket_settlement.rs"]
mod settlement;
