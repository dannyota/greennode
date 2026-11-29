use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

use greennode::cli::{Invocation, run_invocation};
#[cfg(debug_assertions)]
use greennode_sdk::ServiceAccountAuth;
#[cfg(debug_assertions)]
use greennode_sdk::testing::with_service_account_loopback;
use greennode_sdk::testing::{Product, Response, Server, with_product_loopback};
use greennode_sdk::{
    ConfigOptions, ConfigSource, EndpointOverrides, RequestContext, Secret, SystemClock,
};

const REGIONS: &str = include_str!("../../greennode-sdk/tests/fixtures/storage/list_regions.json");
const PROJECTS: &str =
    include_str!("../../greennode-sdk/tests/fixtures/storage/list_projects.json");
const KEYS: &str = include_str!("../../greennode-sdk/tests/fixtures/storage/list_s3_keys.json");

struct Source;

impl ConfigSource for Source {
    fn var_os(&self, name: &OsStr) -> Option<OsString> {
        (name == "GREENNODE_REGION").then(|| "hcm-3".into())
    }
}

fn response(body: &str) -> Response {
    Response::Http {
        status: "200 OK".into(),
        headers: vec![
            ("Content-Length".into(), body.len().to_string()),
            ("Content-Type".into(), "application/json".into()),
        ],
        body: body.as_bytes().to_vec(),
    }
}

fn run(args: &[&str], server: &Server) -> (ExitCode, Vec<u8>, Vec<u8>) {
    run_with_options(
        args,
        server,
        ConfigOptions::default().with_static_token(Secret::new("toy-storage-token")),
    )
}

fn run_with_options(
    args: &[&str],
    server: &Server,
    options: ConfigOptions,
) -> (ExitCode, Vec<u8>, Vec<u8>) {
    let options = options.with_endpoint_overrides(EndpointOverrides {
        storage: Some(server.origin.clone()),
        ..Default::default()
    });
    run_configured(
        args,
        with_product_loopback(Product::Storage, options, server),
    )
}

fn run_configured(args: &[&str], options: ConfigOptions) -> (ExitCode, Vec<u8>, Vec<u8>) {
    let (context, _) = RequestContext::new();
    let mut stdin = std::io::empty();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let status = runtime.block_on(run_invocation(Invocation {
        args: std::iter::once("greennode")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect(),
        source: &Source,
        config_options: options,
        stdin: &mut stdin,
        stdout: &mut stdout,
        stderr: &mut stderr,
        stdin_terminal: false,
        stdout_terminal: false,
        stderr_terminal: false,
        clock: &SystemClock,
        context: &context,
    }));
    (status, stdout, stderr)
}

macro_rules! cases {
    ($op:literal, $bodies:expr, $flags:expr) => {
        (
            $op,
            $bodies,
            $flags,
            [
                include_str!(concat!("fixtures/storage/", $op, ".json.golden")),
                include_str!(concat!("fixtures/storage/", $op, ".table.golden")),
                include_str!(concat!("fixtures/storage/", $op, ".text.golden")),
            ],
        )
    };
}

#[test]
fn storage_reads_match_go_renderers() {
    for (op, bodies, flags, goldens) in [
        cases!("list-regions", &[REGIONS][..], &[][..]),
        cases!("list-projects", &[REGIONS, PROJECTS][..], &[][..]),
        cases!(
            "list-s3-keys",
            &[REGIONS, KEYS][..],
            &["--project-id", "project-1"][..]
        ),
    ] {
        for (format, expected) in ["json", "table", "text"].into_iter().zip(goldens) {
            let server = Server::start(bodies.iter().map(|body| response(body)).collect());
            let mut args = vec!["--output", format, "storage", op];
            args.extend_from_slice(flags);
            let (status, stdout, stderr) = run(&args, &server);
            assert_eq!(status, ExitCode::SUCCESS, "{op}/{format}");
            assert!(stderr.is_empty(), "{op}/{format}");
            assert!(
                stdout == expected.as_bytes(),
                "{op}/{format} output differs"
            );
            assert_eq!(server.requests(), bodies.len());
        }
    }
}

#[test]
fn storage_s3_key_list_requires_project_id_before_network() {
    let server = Server::start(Vec::new());
    let (status, stdout, _) = run(&["storage", "list-s3-keys"], &server);
    assert_eq!(status, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert_eq!(server.requests(), 0);
}

#[test]
fn omitted_storage_list_renders_as_empty_array() {
    let empty = include_str!("../../greennode-sdk/tests/fixtures/storage/list_projects_empty.json");
    let server = Server::start(vec![response(REGIONS), response(empty)]);
    let (status, stdout, stderr) = run(&["--output", "json", "storage", "list-projects"], &server);
    assert_eq!(status, ExitCode::SUCCESS);
    assert!(stderr.is_empty());
    assert_eq!(stdout, b"{\n  \"Items\": []\n}\n");
}

#[test]
fn storage_read_error_stderr_and_exit_match_go() {
    let http_refusal = Response::Http {
        status: "400 Bad Request".into(),
        headers: vec![(
            "Content-Length".into(),
            br#"{"message":"storage request refused"}"#.len().to_string(),
        )],
        body: br#"{"message":"storage request refused"}"#.to_vec(),
    };
    let too_large = Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), ((8 << 20) + 1).to_string())],
        body: vec![b' '; (8 << 20) + 1],
    };
    let truncated = Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 90\r\n\r\n{".to_vec());
    for (response, expected) in [
        (
            response(r#"{"success":false,"code":1.3e2}"#),
            include_bytes!("fixtures/storage/refused.stderr.golden").as_slice(),
        ),
        (
            response(r#"{"success":true,"datas":[{"status":"bad"}]}"#),
            include_bytes!("fixtures/storage/scalar-decode.stderr.golden").as_slice(),
        ),
        (
            response("{"),
            include_bytes!("fixtures/storage/malformed.stderr.golden").as_slice(),
        ),
        (
            http_refusal,
            include_bytes!("fixtures/storage/http-refused.stderr.golden").as_slice(),
        ),
        (
            too_large,
            include_bytes!("fixtures/storage/body-limit.stderr.golden").as_slice(),
        ),
        (
            truncated,
            include_bytes!("fixtures/storage/truncated.stderr.golden").as_slice(),
        ),
    ] {
        let server = Server::start(vec![response]);
        let (status, stdout, stderr) = run(&["storage", "list-regions"], &server);
        assert_eq!(status, ExitCode::from(1));
        assert!(stdout.is_empty());
        assert!(stderr == expected, "storage stderr differs from golden");
    }
}

#[test]
fn storage_scalar_rows_keep_the_go_decode_stderr() {
    let scalar = r#"{"success":true,"datas":[1]}"#;
    for (command, bodies, expected) in [
        ("list-regions", &[scalar][..], include_bytes!("fixtures/storage/scalar-decode.stderr.golden").as_slice()),
        ("list-projects", &[REGIONS, scalar][..], b"{\"error\":{\"code\":\"RequestFailed\",\"message\":\"storage.ListProjects: request failed (status 200)\",\"status\":200,\"operation\":\"storage.ListProjects\"}}\n".as_slice()),
    ] {
        let server = Server::start(bodies.iter().map(|body| response(body)).collect());
        let (status, stdout, stderr) = run(&["storage", command], &server);
        assert_eq!(status, ExitCode::from(1));
        assert!(stdout.is_empty());
        assert!(stderr == expected, "storage scalar row stderr differs from Go");
    }
}

#[test]
fn storage_key_inventory_publishes_only_when_all_secrets_are_admitted() {
    for count in [256, 257] {
        let keys = serde_json::json!({"success":true,"datas":(0..count).map(|i| serde_json::json!({"secretKey":format!("toy-issued-{i}")})).collect::<Vec<_>>()}).to_string();
        let server = Server::start(vec![response(REGIONS), response(&keys)]);
        let (status, stdout, stderr) = run(
            &[
                "--output",
                "json",
                "--query",
                "{Items: length(Items)}",
                "storage",
                "list-s3-keys",
                "--project-id",
                "project-1",
            ],
            &server,
        );
        if count == 256 {
            assert_eq!(status, ExitCode::SUCCESS);
            assert!(stdout == b"{\n  \"Items\": 256\n}\n");
        } else {
            assert_eq!(status, ExitCode::from(1));
            assert!(stdout.is_empty());
        }
        assert!(stderr.is_empty());
        assert_eq!(server.requests(), 2);
    }
}

#[test]
fn storage_dial_and_tls_stderr_match_go() {
    let server = Server::start(Vec::new());
    let options = || {
        ConfigOptions::default()
            .with_static_token(Secret::new("toy-storage-token"))
            .with_endpoint_overrides(EndpointOverrides {
                storage: Some(server.origin.clone()),
                ..Default::default()
            })
    };
    let trusted = with_product_loopback(Product::Storage, options(), &server);
    let args = ["storage", "list-regions"];
    let (status, stdout, stderr) = run_configured(&args, options());
    assert_eq!(status, ExitCode::from(1));
    assert!(stdout.is_empty());
    assert!(stderr == include_bytes!("fixtures/storage/tls.stderr.golden"));
    assert_eq!(server.requests(), 0);
    drop(server);
    let (status, stdout, stderr) = run_configured(&args, trusted);
    assert_eq!(status, ExitCode::from(1));
    assert!(stdout.is_empty());
    assert!(stderr == include_bytes!("fixtures/storage/failed-dial.stderr.golden"));
}

#[cfg(debug_assertions)]
#[test]
fn iam_sign_in_stderr_matches_go() {
    let product = Server::start(Vec::new());
    let auth = Server::start(vec![
        response(r#"<input name="_csrf" value="csrf">"#),
        response("form displayed again"),
    ]);
    let iam = greennode_sdk::IamUserAuth::new(
        "root@example.test".into(),
        "user".into(),
        Secret::new("toy-password"),
    )
    .with_signin_base_url(auth.origin.clone());
    let options = greennode_sdk::testing::with_iam_user_loopback(
        ConfigOptions::default().with_iam_user(iam),
        &auth,
    );
    let (status, stdout, stderr) =
        run_with_options(&["storage", "list-regions"], &product, options);
    assert_eq!(status, ExitCode::from(3));
    assert!(stdout.is_empty());
    assert!(
        stderr == include_bytes!("fixtures/storage/iam-sign-in.stderr.golden"),
        "storage stderr differs from golden"
    );
    assert_eq!(auth.requests(), 2);
}

#[cfg(debug_assertions)]
#[test]
fn signin_error_never_prints_client_id_as_status() {
    let server = Server::start(Vec::new());
    let auth = Server::start(vec![Response::Http {
        status: "401 Unauthorized".into(),
        headers: vec![("Content-Length".into(), "0".into())],
        body: Vec::new(),
    }]);
    let options = with_service_account_loopback(
        ConfigOptions::default().with_service_account(ServiceAccountAuth::new(
            "401".into(),
            Secret::new("toy-secret"),
        )),
        &auth,
    );
    let (status, stdout, stderr) = run_with_options(&["storage", "list-regions"], &server, options);
    assert_eq!(status, ExitCode::from(3));
    assert!(stdout.is_empty());
    assert!(!stderr.windows(3).any(|bytes| bytes == b"401"));
}

#[cfg(debug_assertions)]
#[test]
fn storage_sign_in_error_stderr_and_exit_match_go() {
    let server = Server::start(Vec::new());
    let auth = Server::start(vec![Response::Http {
        status: "401 Unauthorized".into(),
        headers: vec![("Content-Length".into(), "0".into())],
        body: Vec::new(),
    }]);
    let options = with_service_account_loopback(
        ConfigOptions::default().with_service_account(ServiceAccountAuth::new(
            "toy-client".into(),
            Secret::new("toy-secret"),
        )),
        &auth,
    );
    let (status, stdout, stderr) = run_with_options(&["storage", "list-regions"], &server, options);
    assert_eq!(status, ExitCode::from(3));
    assert!(stdout.is_empty());
    assert!(
        stderr == include_bytes!("fixtures/storage/sign-in.stderr.golden"),
        "storage stderr differs from golden"
    );
    assert_eq!(server.requests(), 0);
    assert_eq!(auth.requests(), 1);
}
