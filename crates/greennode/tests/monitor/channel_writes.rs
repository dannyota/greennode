use super::{Source, response};
use greennode::cli::{Invocation, run_invocation};
use greennode_sdk::testing::{Product, Server, with_write_loopback};
use greennode_sdk::{ConfigOptions, RequestContext, Secret, SystemClock};
use std::{ffi::OsString, process::ExitCode};

const TOKEN: &str = "toy-monitor-write-token";
pub(super) fn invoke(args: &[&str], server: &Server) -> (ExitCode, Vec<u8>, Vec<u8>) {
    invoke_with_options(args, server, ConfigOptions::default())
}

pub(super) fn invoke_with_options(
    args: &[&str],
    server: &Server,
    options: ConfigOptions,
) -> (ExitCode, Vec<u8>, Vec<u8>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(invoke_async(args, server, options))
}

pub(super) async fn invoke_async(
    args: &[&str],
    server: &Server,
    options: ConfigOptions,
) -> (ExitCode, Vec<u8>, Vec<u8>) {
    let context = RequestContext::new().0;
    let (mut stdin, mut stdout, mut stderr) = (std::io::empty(), Vec::new(), Vec::new());
    let options = options.with_static_token(Secret::new(TOKEN));
    let options = with_write_loopback(Product::Monitor, options, server);
    let options = if matches!(
        args.first(),
        Some(&"delete-notification-quota" | &"delete-synthetic-quota")
    ) {
        with_write_loopback(Product::Dashboard, options, server)
    } else {
        options
    };
    let status = run_invocation(Invocation {
        args: ["greennode", "monitor"]
            .into_iter()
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
        clock: std::sync::Arc::new(SystemClock),
        context: &context,
    })
    .await;
    assert!(!String::from_utf8_lossy(&stdout).contains(TOKEN));
    assert!(!String::from_utf8_lossy(&stderr).contains(TOKEN));
    (status, stdout, stderr)
}
macro_rules! fixture {
    ($file:literal) => {
        include_str!(concat!(
            "../../../greennode-sdk/tests/fixtures/monitor/",
            $file,
            ".json"
        ))
    };
}
macro_rules! golden {
    ($op:literal) => {
        [
            include_str!(concat!("../fixtures/monitor/", $op, ".json.golden")),
            include_str!(concat!("../fixtures/monitor/", $op, ".table.golden")),
            include_str!(concat!("../fixtures/monitor/", $op, ".text.golden")),
        ]
    };
}
#[test]
fn reserved_key_is_rejected_before_channel_guard_rereads_input() {
    let server = Server::start(vec![]);
    let (status, _, stderr) = invoke(
        &[
            "create-channel",
            "--name",
            "toy",
            "--type",
            "Email",
            "--cli-input-json",
            r#"{"Headers":[],"Other":{"a":1,"$serde_json::private::RawValue":2}}"#,
        ],
        &server,
    );
    assert_eq!(status, ExitCode::from(2));
    let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(error["error"]["code"], "InvalidUsage");
    assert_eq!(
        error["error"]["message"],
        "--cli-input-json: invalid JSON object"
    );
    assert_eq!(server.requests(), 0);
}

#[test]
fn channel_writes_match_go_and_mask_file_credentials_before_queries_and_rendering() {
    let path = std::env::temp_dir().join(format!(
        "greennode-monitor-channel-{}.json",
        getrandom::u64().unwrap()
    ));
    std::fs::write(&path,r#"{"Address":"https://example.test/secret-path","Headers":[{"Key":"X-Hook","Value":"toy-hook"}]}"#).unwrap();
    let address = format!("file://{}", path.display());
    for (operation, flags, body, goldens) in [
        (
            "create-channel",
            &[
                "--name",
                "Alerts",
                "--type",
                "Webhook",
                "--cli-input-json",
                address.as_str(),
            ][..],
            &[fixture!("created_channel")][..],
            golden!("create-channel"),
        ),
        (
            "update-channel",
            &["--channel-id", "channel-1", "--name", "Changed"][..],
            &[fixture!("remaining_channels"), ""][..],
            golden!("update-channel"),
        ),
        (
            "delete-channel",
            &["--channel-id", "channel-1", "--yes"][..],
            &[""][..],
            golden!("delete-channel"),
        ),
        (
            "send-channel-otp",
            &["--type", "Email", "--address", "example@example.test"][..],
            &[fixture!("sent_channel_otp")][..],
            golden!("send-channel-otp"),
        ),
    ] {
        for (format, golden) in ["json", "table", "text"].into_iter().zip(goldens) {
            let server = Server::start(body.iter().map(|b| response(b)).collect());
            let mut args = vec![operation, "--output", format];
            args.extend(flags);
            let (status, stdout, stderr) = invoke(&args, &server);
            assert_eq!(status, ExitCode::SUCCESS, "{operation}/{format}");
            assert!(stderr.is_empty());
            assert!(stdout == golden.as_bytes(), "{operation}/{format}");
            assert_eq!(server.requests(), body.len());
        }
    }
    std::fs::remove_file(path).unwrap();
}
#[test]
fn delete_channel_requires_the_complete_message_and_exact_id() {
    for (case, message, exit, stderr) in [
        (
            "wrong-suffix",
            "Notification with id channel-A is disabled",
            1,
            include_str!("../fixtures/monitor/delete-channel-wrong-suffix.stderr.golden"),
        ),
        (
            "wrong-case",
            "Notification with id channel-a is not found",
            1,
            include_str!("../fixtures/monitor/delete-channel-wrong-case.stderr.golden"),
        ),
        (
            "complete",
            "NOTIFICATION with id channel-A IS not FOUND",
            4,
            include_str!("../fixtures/monitor/delete-channel-complete.stderr.golden"),
        ),
        (
            "outer-space",
            "  NOTIFICATION with id channel-A IS not FOUND  ",
            4,
            include_str!("../fixtures/monitor/delete-channel-outer-space.stderr.golden"),
        ),
    ] {
        let server = Server::start(vec![super::response_with_status(
            "400 Bad Request",
            &serde_json::json!({"message": message}).to_string(),
        )]);
        let (status, stdout, actual) = invoke(
            &["delete-channel", "--channel-id", "channel-A", "--yes"],
            &server,
        );
        assert_eq!(status, ExitCode::from(exit), "{case}");
        assert!(stdout.is_empty());
        assert_eq!(actual, stderr.as_bytes(), "{case}");
        assert_eq!(server.heads().len(), 1);
        assert!(
            server.heads()[0]
                .starts_with(b"DELETE /notification-gateway/api/v1/notification/channel-A ")
        );
    }
}

#[test]
fn literal_channel_secrets_and_destructive_or_read_only_guard_failures_send_nothing() {
    for args in [
        &[
            "create-channel",
            "--name",
            "x",
            "--type",
            "Webhook",
            "--address",
            "https://example.test/label",
        ][..],
        &[
            "update-channel",
            "--channel-id",
            "channel-1",
            "--cli-input-json",
            r#"{"Address":"redacted-value"}"#,
        ][..],
        &[
            "send-channel-otp",
            "--type",
            "Email",
            "--address",
            "example@example.test",
            "--read-only",
        ][..],
        &["delete-channel", "--channel-id", "channel-1"][..],
    ] {
        let server = Server::start(vec![]);
        let (status, stdout, stderr) = invoke(args, &server);
        assert_eq!(status, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert!(!String::from_utf8_lossy(&stderr).contains("redacted-value"));
        assert_eq!(server.requests(), 0);
    }
}

#[test]
fn channel_refuses_duplicate_top_level_fields_before_requests() {
    let server = Server::start(vec![]);
    let (status, _, _) = invoke(
        &[
            "create-channel",
            "--type",
            "Email",
            "--address",
            "fixture@example.test",
            "--cli-input-json",
            r#"{"Name":false,"Name":"Fixture"}"#,
        ],
        &server,
    );
    assert_eq!(status, ExitCode::from(2));
    assert_eq!(server.requests(), 0);
}

#[test]
fn folded_literal_address_is_refused_as_an_unknown_field() {
    let server = Server::start(vec![response("{}")]);
    let (status, _, stderr) = invoke(
        &[
            "update-channel",
            "--channel-id",
            "channel-1",
            "--cli-input-json",
            r#"{"Addreſſ":"toy-value"}"#,
        ],
        &server,
    );
    assert_eq!(status, ExitCode::from(2));
    let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert!(error["error"]["code"] == "InvalidUsage", "wrong error code");
    assert!(
        error["error"]["message"] == "--cli-input-json: unknown field",
        "wrong rejection reason"
    );
    assert!(
        !String::from_utf8_lossy(&stderr).contains("toy-value"),
        "stderr contained a secret"
    );
    assert_eq!(server.requests(), 0);
}

#[test]
fn folded_literal_headers_are_refused_as_an_unknown_field() {
    let server = Server::start(vec![response("{}")]);
    let (status, _, stderr) = invoke(
        &[
            "update-channel",
            "--channel-id",
            "channel-1",
            "--cli-input-json",
            r#"{"Headerſ":[{"Key":"x","Value":"toy-value"}]}"#,
        ],
        &server,
    );
    assert_eq!(status, ExitCode::from(2));
    let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert!(error["error"]["code"] == "InvalidUsage", "wrong error code");
    assert!(
        error["error"]["message"] == "--cli-input-json: unknown field",
        "wrong rejection reason"
    );
    assert!(
        !String::from_utf8_lossy(&stderr).contains("toy-value"),
        "stderr contained a secret"
    );
    assert_eq!(server.requests(), 0);
}

#[test]
fn folded_sms_type_reaches_sdk_validation_without_requests() {
    let server = Server::start(vec![]);
    let (status, _, stderr) = invoke(
        &[
            "create-channel",
            "--name",
            "x",
            "--type",
            "ſmſ",
            "--address",
            "fixture@example.test",
        ],
        &server,
    );
    assert_eq!(status, ExitCode::from(2));
    let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(error["error"]["code"], "InvalidUsage");
    assert!(
        String::from_utf8_lossy(&stderr)
            .contains("requires Type Email, Slack, SMS, Telegram, or Webhook")
    );
    assert_eq!(server.requests(), 0);
}
