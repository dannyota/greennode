use super::*;

#[test]
fn renewal_write_requires_an_explicit_setting_before_network() {
    let server = Server::start(Vec::new());
    for flags in [&[][..], &["--cli-input-json", r#"{"Enabled":null}"#][..]] {
        let mut args = vec!["storage", "put-project-auto-renew", "--project-id", "new-1"];
        args.extend(flags);
        let (exit, stdout, stderr) = run(&args, &server);
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert!(
            stderr
                == include_bytes!(
                    "../fixtures/storage/project-auto-renew-enabled-missing.stderr.golden"
                )
        );
    }
    assert_eq!(server.requests(), 0);
}

const PROJECT: &str = r#"{"success":true,"datas":[{"projectId":"new-1","projectName":"backups","regionId":"region-hcm","regionName":"HCM04","status":1,"totalQuota":30,"projectType":1,"projectTypeName":"Gold","purchaseTypeId":4,"purchaseTypeName":"Pay monthly","enableAutoRenew":false,"autoRenewPeriod":0}]}"#;
const RESOURCE: &str = r#"{"code":200,"data":{"data":[{"artifactId":"new-1","artifactType":"object-storage","product":"vstorage","billingType":"PREPAID","channel":0,"endBillingTime":1890000000123,"renewType":"MANUAL","renewPeriod":null}]}}"#;
const ACCOUNT: &str = r#"{"code":200,"data":{"accountId":12580}}"#;
const ACCEPTED: &str = r#"{"code":200,"data":{"successAll":true,"errorAutoRenewResources":[]}}"#;

macro_rules! expected {
    ($op:literal) => {
        [
            include_str!(concat!("../fixtures/storage/", $op, ".json.golden")),
            include_str!(concat!("../fixtures/storage/", $op, ".table.golden")),
            include_str!(concat!("../fixtures/storage/", $op, ".text.golden")),
        ]
    };
}

fn run_renewal(args: &[&str], server: &Server) -> (ExitCode, Vec<u8>, Vec<u8>) {
    run_renewal_with_clock(args, server, greennode_sdk::testing::retry_clock())
}

fn run_renewal_with_clock(
    args: &[&str],
    server: &Server,
    clock: std::sync::Arc<dyn greennode_sdk::Clock>,
) -> (ExitCode, Vec<u8>, Vec<u8>) {
    let options = ConfigOptions::default().with_static_token(Secret::new("toy-storage-token"));
    let options = with_product_loopback(Product::Storage, options, server);
    let options = with_product_loopback(Product::Billing, options, server);
    run_configured(args, greennode_sdk::testing::with_clock(options, clock))
}

fn price_replies(quote: &str) -> Vec<Response> {
    let regions = REGIONS.replace("region-id-2", "region-hcm");
    [&*regions, PROJECT, RESOURCE, PROJECT_TYPES, PURCHASE_TYPES]
        .into_iter()
        .chain(CATALOG_CONFIG)
        .chain([quote])
        .map(response)
        .collect()
}

#[test]
fn renewal_output_matches_go_in_each_format() {
    for (op, flags, expected) in [
        (
            "get-project-auto-renew",
            &["--period-months", "3"][..],
            expected!("get-project-auto-renew"),
        ),
        (
            "put-project-auto-renew",
            &["--enabled=true", "--max-price", "30000"][..],
            expected!("put-project-auto-renew"),
        ),
    ] {
        for (format, expected) in ["json", "table", "text"].into_iter().zip(expected) {
            let mut replies = price_replies(GOLD_QUOTE);
            if op.starts_with("put-") {
                let project = PROJECT.replace(
                    r#""enableAutoRenew":false,"autoRenewPeriod":0"#,
                    r#""enableAutoRenew":true,"autoRenewPeriod":1"#,
                );
                let resource = RESOURCE.replace(
                    r#""renewType":"MANUAL","renewPeriod":null"#,
                    r#""renewType":"AUTO-RENEW","renewPeriod":1"#,
                );
                let account = match format {
                    "json" => ACCOUNT.replace("12580", "123"),
                    "table" => ACCOUNT.replace("12580", "30000"),
                    _ => ACCOUNT.into(),
                };
                replies.extend(
                    [&account, ACCEPTED, &project, &resource]
                        .into_iter()
                        .map(response),
                );
            }
            let count = replies.len();
            let server = Server::start(replies);
            let mut args = vec!["--output", format, "storage", op, "--project-id", "new-1"];
            args.extend(flags);
            let (exit, stdout, stderr) = run_renewal(&args, &server);
            assert_eq!(exit, ExitCode::SUCCESS, "{op}/{format}");
            assert!(stderr.is_empty(), "{op}/{format} emitted an error");
            assert!(
                stdout == expected.as_bytes(),
                "{op}/{format} differs from Go"
            );
            assert_eq!(server.requests(), count);
        }
    }
}

#[test]
fn renewal_quote_failure_code_matches_go() {
    let regions = REGIONS.replace("region-id-2", "region-hcm");
    let server = Server::start(vec![
        response(&regions),
        response(PROJECT),
        response(RESOURCE),
        response(PROJECT_TYPES),
        response(
            r#"{"success":false,"code":"ReadFailed","errorMsg":"purchase types unavailable"}"#,
        ),
    ]);
    let (exit, stdout, stderr) = run_renewal(
        &[
            "storage",
            "get-project-auto-renew",
            "--project-id",
            "new-1",
            "--query",
            "State.PriceErrorCode",
        ],
        &server,
    );
    assert_eq!(exit, ExitCode::SUCCESS);
    assert!(stderr.is_empty());
    assert!(
        stdout == include_bytes!("../fixtures/storage/project-auto-renew-quote-failed.json.golden"),
        "renewal quote failure stdout differs from Go"
    );
    assert_eq!(server.requests(), 5);
}

#[test]
fn renewal_table_queries_use_the_sdk_shape() {
    let server = Server::start(price_replies(GOLD_QUOTE));
    let (exit, stdout, stderr) = run_renewal(
        &[
            "storage",
            "get-project-auto-renew",
            "--cli-input-json",
            r#"{"ProjectID":"new-1","Region":"hcm04"}"#,
            "--output",
            "table",
            "--query",
            "State.{MonthlyPrice:MonthlyPrice,EndTime:EndTime}",
        ],
        &server,
    );
    assert_eq!(exit, ExitCode::SUCCESS);
    assert!(stderr.is_empty());
    assert!(
        stdout
            .windows(b"2029-11-22T00:00:00.123Z".len())
            .any(|span| span == b"2029-11-22T00:00:00.123Z")
    );
    assert!(
        stdout
            .windows(b"MonthlyPrice".len())
            .any(|span| span == b"MonthlyPrice")
    );
}

#[test]
fn renewal_read_only_refuses_an_explicit_disable_without_requests() {
    let server = Server::start(Vec::new());
    let (exit, stdout, stderr) = run_renewal(
        &[
            "--read-only",
            "storage",
            "put-project-auto-renew",
            "--project-id",
            "new-1",
            "--enabled=false",
        ],
        &server,
    );
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert!(
        stderr == include_bytes!("../fixtures/storage/project-auto-renew-read-only.stderr.golden")
    );
    assert_eq!(server.requests(), 0);
}

#[test]
fn renewal_failures_match_go_exit_codes_and_stderr() {
    let regions = REGIONS.replace("region-id-2", "region-hcm");
    let absent = vec![
        response(&regions),
        response(r#"{"success":true,"datas":[]}"#),
    ];
    let mut rejected = price_replies(GOLD_QUOTE);
    rejected.extend(
        [
            ACCOUNT,
            r#"{"code":200,"data":{"successAll":false,"errorAutoRenewResources":[]}}"#,
            PROJECT,
            RESOURCE,
        ]
        .into_iter()
        .map(response),
    );
    for (op, flags, replies, status, expected) in [
        (
            "get-project-auto-renew",
            &[][..],
            absent,
            4,
            include_bytes!("../fixtures/storage/project-auto-renew-project-absent.stderr.golden")
                .as_slice(),
        ),
        (
            "put-project-auto-renew",
            &["--enabled=true", "--max-price", "29999"][..],
            price_replies(GOLD_QUOTE),
            1,
            include_bytes!("../fixtures/storage/project-auto-renew-over-cap.stderr.golden")
                .as_slice(),
        ),
        (
            "put-project-auto-renew",
            &["--enabled=true", "--max-price", "30000"][..],
            rejected,
            1,
            include_bytes!("../fixtures/storage/project-auto-renew-rejected.stderr.golden")
                .as_slice(),
        ),
    ] {
        let count = replies.len();
        let server = Server::start(replies);
        let mut args = vec!["storage", op, "--project-id", "new-1"];
        args.extend(flags);
        let (exit, stdout, stderr) = run_renewal(&args, &server);
        assert_eq!(exit, ExitCode::from(status));
        assert!(stdout.is_empty());
        let expected = std::str::from_utf8(expected).unwrap().replace(
            "vngcloud: quoted price is above MaxPrice",
            "greennode: quoted price is above MaxPrice",
        );
        assert!(
            stderr == expected.as_bytes(),
            "renewal stderr differs from Go"
        );
        assert_eq!(server.requests(), count);
    }
}

#[test]
fn renewal_disable_accepts_json_false_and_an_explicit_flag_override() {
    let regions = REGIONS.replace("region-id-2", "region-hcm");
    let project = PROJECT.replace(
        r#""enableAutoRenew":false,"autoRenewPeriod":0"#,
        r#""enableAutoRenew":true,"autoRenewPeriod":1"#,
    );
    let resource = RESOURCE.replace(
        r#""renewType":"MANUAL","renewPeriod":null"#,
        r#""renewType":"AUTO-RENEW","renewPeriod":1"#,
    );
    for flags in [
        &[
            "--cli-input-json",
            r#"{"ProjectID":"new-1","Enabled":false}"#,
        ][..],
        &[
            "--cli-input-json",
            r#"{"ProjectID":"new-1","Enabled":true}"#,
            "--enabled=false",
        ][..],
    ] {
        let server = Server::start(
            [
                &*regions, &project, &resource, ACCOUNT, ACCEPTED, PROJECT, RESOURCE,
            ]
            .into_iter()
            .map(response)
            .collect(),
        );
        let mut args = vec!["storage", "put-project-auto-renew", "--output", "table"];
        args.extend(flags);
        let (exit, stdout, stderr) = run_renewal(&args, &server);
        assert_eq!(exit, ExitCode::SUCCESS);
        assert!(stderr.is_empty());
        let stdout = String::from_utf8_lossy(&stdout);
        for expected in ["none scheduled", "unavailable", "Changed"] {
            assert!(stdout.contains(expected));
        }
        assert_eq!(server.requests(), 7);
    }
}

#[test]
fn renewal_help_explains_how_the_price_cap_is_calculated() {
    let server = Server::start(Vec::new());
    let (exit, stdout, stderr) =
        run_renewal(&["storage", "put-project-auto-renew", "--help"], &server);
    assert_eq!(exit, ExitCode::SUCCESS);
    assert!(stderr.is_empty());
    let text = String::from_utf8_lossy(&stdout);
    let help = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(help.contains("Disable needs no price or quote"));
    assert!(help.contains("Disable does not cancel a charge already in progress."));
    assert!(text.replace('`', "").split_whitespace().collect::<Vec<_>>().join(" ").contains(
        "--max-price checks today's estimated renewal charge: monthly quote times months, VAT included."
    ));
    assert_eq!(server.requests(), 0);
}

#[test]
fn renewal_distinguishes_conflicting_and_identical_project_lists() {
    let regions = REGIONS.replace("region-id-2", "region-hcm");
    let (_, list) = PROJECT.split_once(r#""datas":"#).unwrap();
    let list = list.strip_suffix('}').unwrap();
    let identical = list.replace(r#""totalQuota":30"#, r#""totalQuota":30.0"#);
    for (data, expected) in [
        (
            "[]",
            include_bytes!("../fixtures/storage/project-auto-renew-lists-differ.stderr.golden")
                .as_slice(),
        ),
        (
            &*identical,
            include_bytes!("../fixtures/storage/project-auto-renew-lists-identical.stderr.golden")
                .as_slice(),
        ),
    ] {
        let projects = format!(r#"{{"success":true,"data":{data},"datas":{list}}}"#);
        let server = Server::start(vec![response(&regions), response(&projects)]);
        let (exit, stdout, stderr) = run_renewal(
            &["storage", "get-project-auto-renew", "--project-id", "new-1"],
            &server,
        );
        assert_eq!(exit, ExitCode::from(1));
        assert!(stdout.is_empty());
        assert!(
            stderr == expected,
            "the project list diagnostic differs from Go"
        );
        assert_eq!(server.requests(), 2);
    }
}

#[test]
fn renewal_timeout_reports_the_go_cause_and_recovery() {
    use greennode_sdk::testing::ResponseBodyClock;
    use std::{sync::Arc, time::Duration};

    let regions = REGIONS.replace("region-id-2", "region-hcm");
    let project = PROJECT.replace(
        r#""enableAutoRenew":false,"autoRenewPeriod":0"#,
        r#""enableAutoRenew":true,"autoRenewPeriod":1"#,
    );
    let resource = RESOURCE.replace(
        r#""renewType":"MANUAL","renewPeriod":null"#,
        r#""renewType":"AUTO-RENEW","renewPeriod":1"#,
    );
    let server = Server::start(
        [
            &*regions, &project, &resource, ACCOUNT, ACCEPTED, &project, &resource,
        ]
        .into_iter()
        .map(response)
        .collect(),
    );
    let clock = Arc::new(ResponseBodyClock::new());
    let (exit, stdout, stderr) = std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            run_renewal_with_clock(
                &[
                    "storage",
                    "put-project-auto-renew",
                    "--project-id",
                    "new-1",
                    "--enabled=false",
                ],
                &server,
                clock.clone(),
            )
        });
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                clock.wait_for_sleep(Duration::from_secs(2)).await;
                clock.advance(Duration::from_secs(30));
            });
        task.join().unwrap()
    });
    assert_eq!(exit, ExitCode::from(1));
    assert!(String::from_utf8_lossy(&stdout).contains("\"Changed\": false"));
    assert!(
        stderr == include_bytes!("../fixtures/storage/project-auto-renew-timeout.stderr.golden"),
        "the confirmation timeout diagnostic differs from Go"
    );
    assert_eq!(server.requests(), 7);
}

#[test]
fn renewal_project_list_diagnostics_match_go() {
    let duplicate_envelope = include_bytes!(
        "../fixtures/storage/project-auto-renew-duplicate-envelope-key.stderr.golden"
    )
    .as_slice();
    for (body, expected) in [
        (
            r#"{"success":true,"data":[{"x":{"$serde_json::private::Number":"30"}}],"datas":[{"x":30}]}"#,
            include_bytes!(
                "../fixtures/storage/project-auto-renew-number-key-conflict.stderr.golden"
            )
            .as_slice(),
        ),
        (
            r#"{"success":false,"success":true,"datas":[]}"#,
            duplicate_envelope,
        ),
        (
            r#"{"success":false,"success":true,"Success":true,"datas":[]}"#,
            duplicate_envelope,
        ),
        (
            r#"{"success":true,"datas":[{"projectId":"old","projectId":"new-1"}]}"#,
            include_bytes!(
                "../fixtures/storage/project-auto-renew-duplicate-list-key.stderr.golden"
            )
            .as_slice(),
        ),
    ] {
        let server = Server::start(vec![response(REGIONS), response(body)]);
        let (exit, stdout, stderr) = run_renewal(
            &["storage", "get-project-auto-renew", "--project-id", "new-1"],
            &server,
        );
        assert_eq!(exit, ExitCode::from(1));
        assert!(stdout.is_empty());
        assert!(
            stderr == expected,
            "renewal project-list stderr differs from Go"
        );
        assert_eq!(server.requests(), 2);
    }
}

#[test]
fn renewal_project_list_envelope_aliases_match_go() {
    for body in [
        r#"{"success":false,"Success":true,"datas":[]}"#,
        r#"{"Success":false,"SUCCESS":true,"datas":[]}"#,
        r#"{"success":true,"datas":[],"Datas":[]}"#,
    ] {
        let server = Server::start(vec![response(REGIONS), response(body)]);
        let (exit, stdout, stderr) = run_renewal(
            &["storage", "get-project-auto-renew", "--project-id", "new-1"],
            &server,
        );
        assert_eq!(exit, ExitCode::from(1));
        assert!(stdout.is_empty());
        assert!(
            stderr
                == include_bytes!(
                    "../fixtures/storage/project-auto-renew-envelope-field-alias.stderr.golden"
                ),
            "renewal envelope alias stderr differs from Go"
        );
        assert_eq!(server.requests(), 2);
    }
}

#[test]
fn renewal_failed_reconciliation_reports_both_causes() {
    let mut replies = price_replies(GOLD_QUOTE);
    replies.extend(
        [
            ACCOUNT,
            r#"{"code":200,"data":{"successAll":false,"errorAutoRenewResources":[]}}"#,
            r#"{"success":false,"code":"ReadFailed","errorMsg":"project inventory unavailable"}"#,
        ]
        .into_iter()
        .map(response),
    );
    let count = replies.len();
    let server = Server::start(replies);
    let (exit, stdout, stderr) = run_renewal(
        &[
            "storage",
            "put-project-auto-renew",
            "--project-id",
            "new-1",
            "--enabled=true",
            "--max-price",
            "30000",
        ],
        &server,
    );
    assert_eq!(exit, ExitCode::from(1));
    assert!(String::from_utf8_lossy(&stdout).contains("\"Changed\": false"));
    let expected =
        include_bytes!("../fixtures/storage/project-auto-renew-reconcile-failed.stderr.golden");
    assert!(
        stderr == expected,
        "renewal reconciliation stderr differs from Go"
    );
    assert_eq!(server.requests(), count);
}

#[test]
fn renewal_region_uuid_or_name_matches_go_output() {
    let [get_json, ..] = expected!("get-project-auto-renew");
    let [put_json, ..] = expected!("put-project-auto-renew");
    for region in ["region-hcm", "HCM04"] {
        let input = format!(r#"{{"ProjectID":"new-1","Region":"{region}"}}"#);
        for (op, flags, expected) in [
            (
                "get-project-auto-renew",
                &["--period-months", "3"][..],
                get_json,
            ),
            (
                "put-project-auto-renew",
                &["--enabled=true", "--max-price", "30000"][..],
                put_json,
            ),
        ] {
            let mut replies = price_replies(GOLD_QUOTE);
            if op.starts_with("put-") {
                let project = PROJECT.replace(
                    r#""enableAutoRenew":false,"autoRenewPeriod":0"#,
                    r#""enableAutoRenew":true,"autoRenewPeriod":1"#,
                );
                let resource = RESOURCE.replace(
                    r#""renewType":"MANUAL","renewPeriod":null"#,
                    r#""renewType":"AUTO-RENEW","renewPeriod":1"#,
                );
                let account = ACCOUNT.replace("12580", "123");
                replies.extend(
                    [&account, ACCEPTED, &project, &resource]
                        .into_iter()
                        .map(response),
                );
            }
            let count = replies.len();
            let server = Server::start(replies);
            let mut args = vec![
                "--output",
                "json",
                "storage",
                op,
                "--cli-input-json",
                &input,
            ];
            args.extend(flags);
            let (exit, stdout, stderr) = run_renewal(&args, &server);
            assert_eq!(exit, ExitCode::SUCCESS, "{op}/{region}");
            assert!(stderr.is_empty(), "{op}/{region} emitted an error");
            assert!(
                stdout == expected.as_bytes(),
                "{op}/{region} differs from Go"
            );
            assert_eq!(server.requests(), count);
        }
    }
}

#[test]
fn renewal_region_conflict_is_refused_before_the_put() {
    let regions = REGIONS.replace("region-id-1", "region-han");
    let project = PROJECT.replace("region-hcm", "region-han");
    for region in ["region-han", "HAN02"] {
        let server = Server::start(vec![
            response(&regions),
            response(&project),
            response(RESOURCE),
        ]);
        let input = format!(r#"{{"ProjectID":"new-1","Region":"{region}"}}"#);
        let (exit, stdout, stderr) = run_renewal(
            &[
                "storage",
                "put-project-auto-renew",
                "--cli-input-json",
                &input,
                "--enabled=true",
                "--max-price",
                "30000",
            ],
            &server,
        );
        assert_eq!(exit, ExitCode::from(1));
        assert!(stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&stderr).contains("project region identity conflicts"),
            "{region} conflict was not reported"
        );
        assert_eq!(server.requests(), 3);
    }
}
