use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

use greennode::cli::{Invocation, run_invocation};
use greennode_sdk::testing::{Response, Server, with_billing_loopback};
use greennode_sdk::{ConfigOptions, ConfigSource, RequestContext, Secret, SystemClock};

struct Source;
impl ConfigSource for Source {
    fn var_os(&self, name: &OsStr) -> Option<OsString> {
        (name == "GREENNODE_REGION").then(|| "hcm-3".into())
    }
}

fn invoke(args: &[&str], body: &str, status: &str) -> (ExitCode, Vec<u8>, Vec<u8>, usize) {
    let server = Server::start(vec![Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }]);
    let (context, _) = RequestContext::new();
    let (mut stdin, mut stdout, mut stderr) = (std::io::empty(), Vec::new(), Vec::new());
    let exit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_invocation(Invocation {
            args: std::iter::once("greennode")
                .chain(args.iter().copied())
                .map(OsString::from)
                .collect(),
            source: &Source,
            config_options: with_billing_loopback(
                ConfigOptions::default().with_static_token(Secret::new("toy-cli-token")),
                &server,
            ),
            stdin: &mut stdin,
            stdout: &mut stdout,
            stderr: &mut stderr,
            stdin_terminal: false,
            stdout_terminal: false,
            stderr_terminal: false,
            clock: std::sync::Arc::new(SystemClock),
            context: &context,
        }));
    assert!(!String::from_utf8_lossy(&stdout).contains("toy-cli-token"));
    assert!(!String::from_utf8_lossy(&stderr).contains("toy-cli-token"));
    (exit, stdout, stderr, server.requests())
}

#[test]
fn read_and_write_reserved_responses_match_malformed() {
    let reserved = r#"{"ordinary":1,"$serde_json::private::RawValue":0}"#;
    let malformed = format!("{{{}", " ".repeat(reserved.len() - 1));
    for (args, status) in [
        (&["billing", "get-balances"][..], "200 OK"),
        (
            &[
                "billing",
                "delete-budget",
                "--budget-uuid",
                "budget-1",
                "--yes",
            ][..],
            "200 OK",
        ),
    ] {
        let expected = invoke(args, &malformed, status);
        let actual = invoke(args, reserved, status);
        assert_eq!(actual, expected);
        assert_eq!(actual.3, 1);
    }
}

#[tokio::test]
async fn dns_preflight_and_post_write_match_malformed_response() {
    use greennode_sdk::dns::{Client, UpdateHostedZoneInput};
    use greennode_sdk::testing::{Product, with_write_loopback};
    use greennode_sdk::{Config, EndpointOverrides};

    let reserved = r#"{"ordinary":1,"$serde_json::private::RawValue":0}"#;
    let malformed = format!("{{{}", " ".repeat(reserved.len() - 1));
    let zone = include_str!("../../greennode-sdk/tests/fixtures/dns/get_hosted_zone.json")
        .replace(r#""status""#, r#""description":"before","status""#);
    for preflight in [true, false] {
        let mut outcomes = Vec::new();
        for bad in [malformed.as_str(), reserved] {
            let response = |status: &str, body: &str| Response::Http {
                status: status.into(),
                headers: vec![("Content-Length".into(), body.len().to_string())],
                body: body.as_bytes().to_vec(),
            };
            let replies = if preflight {
                vec![response("200 OK", bad), response("204 No Content", "")]
            } else {
                vec![
                    response("200 OK", &zone),
                    response("204 No Content", ""),
                    response("200 OK", bad),
                ]
            };
            let server = Server::start(replies);
            let config = Config::new(with_write_loopback(
                Product::Dns,
                ConfigOptions::default()
                    .with_region("hcm-3".into())
                    .with_static_token(Secret::new("toy-dns-token"))
                    .with_project_id("project-1".into())
                    .with_endpoint_overrides(EndpointOverrides {
                        dns: Some(format!("{}/vdns-api/", server.origin)),
                        ..Default::default()
                    }),
                &server,
            ))
            .unwrap();
            let failure = Client::new(&config)
                .update_hosted_zone(
                    &RequestContext::new().0,
                    UpdateHostedZoneInput {
                        description: Some("new".into()),
                        no_wait: true,
                        ..UpdateHostedZoneInput::new("zone-1")
                    },
                )
                .await
                .unwrap_err();
            let error = failure.error();
            let trace: Vec<Vec<Vec<u8>>> = server
                .heads()
                .iter()
                .map(|head| {
                    head.split(|b| *b == b'\n')
                        .filter(|line| !line.starts_with(b"host:") && !line.starts_with(b"Host:"))
                        .map(<[u8]>::to_vec)
                        .collect()
                })
                .collect();
            outcomes.push((
                error.class(),
                error
                    .api_error()
                    .map(|api| (api.code().to_owned(), api.status())),
                failure.write_dispatch(),
                failure
                    .partial()
                    .map(|value| serde_json::to_value(value).unwrap()),
                trace,
                server.bodies(),
            ));
        }
        assert!(outcomes[0] == outcomes[1]);
        assert_eq!(outcomes[0].4.len(), if preflight { 1 } else { 3 });
    }
}

#[tokio::test]
async fn cdn_html_parser_accepts_reserved_text_as_opaque_content() {
    use greennode_sdk::cdn::{Client, ListIpRangesInput};
    use greennode_sdk::testing::{Product, with_product_loopback};
    use greennode_sdk::{Config, EndpointOverrides};
    let fixture = include_str!("../../greennode-sdk/tests/fixtures/cdn/faq-vcdn.html");
    let with_marker = format!("{fixture}<!-- {{\"$serde_json::private::RawValue\":0}} -->");
    let mut results = Vec::new();
    for body in [fixture, with_marker.as_str()] {
        let server = Server::start(vec![Response::Http {
            status: "200 OK".into(),
            headers: vec![
                ("Content-Length".into(), body.len().to_string()),
                ("Content-Type".into(), "text/html".into()),
            ],
            body: body.as_bytes().to_vec(),
        }]);
        let config = Config::new(with_product_loopback(
            Product::Cdn,
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("toy-management-token"))
                .with_endpoint_overrides(EndpointOverrides {
                    cdn_docs: Some(format!("{}/faq/vcdn", server.origin)),
                    cdn: Some(format!("{}/vcdn-api/", server.origin)),
                    ..Default::default()
                }),
            &server,
        ))
        .unwrap();
        let output = Client::new(&config)
            .list_ip_ranges(&RequestContext::new().0, ListIpRangesInput)
            .await
            .unwrap();
        results.push(output.items);
        assert_eq!(server.requests(), 1);
    }
    assert_eq!(results[0], results[1]);
    assert!(!results[0].is_empty());
}

#[test]
fn declared_error_body_matches_malformed() {
    let reserved = r#"{"code":400,"message":"Budget not found: budget-1","ordinary":1,"$serde_json::private::RawValue":0}"#;
    let malformed = format!("{{{}", " ".repeat(reserved.len() - 1));
    let args = [
        "billing",
        "delete-budget",
        "--budget-uuid",
        "budget-1",
        "--yes",
    ];
    let expected = invoke(&args, &malformed, "400 Bad Request");
    let actual = invoke(&args, reserved, "400 Bad Request");
    assert_eq!(actual, expected);
    assert_eq!(actual.3, 1);
}
