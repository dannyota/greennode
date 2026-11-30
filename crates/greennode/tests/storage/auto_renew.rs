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
    let options = ConfigOptions::default().with_static_token(Secret::new("toy-storage-token"));
    let options = with_product_loopback(Product::Storage, options, server);
    let options = with_product_loopback(Product::Billing, options, server);
    run_configured(
        args,
        greennode_sdk::testing::with_clock(options, greennode_sdk::testing::retry_clock()),
    )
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
                replies.extend(
                    [ACCOUNT, ACCEPTED, &project, &resource]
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
        assert!(stderr == expected, "renewal stderr differs from Go");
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
