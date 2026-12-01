use super::*;

#[test]
fn put_accepts_symlink_source_and_checks_timeout_syntax_before_latch() {
    let fixture = Fixture::new();
    let link = fixture.0.join("upload-link");
    symlink(fixture.0.join("input"), &link).unwrap();
    let server = Server::start(vec![response("200 OK", "", &[])]);
    let args = format!("--body={}", link.display());
    assert_eq!(invoke(&fixture, Action::Put, &server, &[&args], true).0, 0);
    assert!(server.bodies()[0] == PAYLOAD.as_bytes());
    let (_, _, stderr) = invoke(
        &fixture,
        Action::Put,
        &server,
        &["--read-only", "--transfer-timeout=bogus"],
        true,
    );
    assert!(stderr.contains("InvalidUsage"));
}

#[test]
fn final_write_failure_preserves_existing_destination_and_reports_progress() {
    let mut fixture = Fixture::new();
    fixture.4 = true;
    let destination = fixture.0.join("destination");
    fs::write(&destination, "previous").unwrap();
    let server = Server::start(vec![response("200 OK", PAYLOAD, &[])]);
    let (status, stdout, stderr) = invoke(
        &fixture,
        Action::Get,
        &server,
        &["--replace", "--yes", "--debug"],
        true,
    );
    assert_eq!(status, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("status=200 bytes=14 code=RequestFailed"));
    assert!(stderr.contains("could not complete object download"));
    assert!(fs::read_to_string(destination).is_ok_and(|text| text == "previous"));
    assert_eq!(server.requests(), 1);
}

#[test]
fn table_limit_and_broken_stdout_preserve_completed_outcome() {
    let query = format!(
        "--query={{{}}}",
        (0..101)
            .map(|i| format!("f{i}: Bucket"))
            .collect::<Vec<_>>()
            .join(",")
    );
    for (action, body, status) in [
        (Action::Copy, COPY_XML, "200 OK"),
        (Action::Delete, "", "204 No Content"),
        (Action::Get, PAYLOAD, "200 OK"),
        (Action::Put, "", "200 OK"),
    ] {
        let fixture = Fixture::new();
        let server = Server::start(vec![response(status, body, &[])]);
        let (exit, _, stderr) =
            invoke(&fixture, action, &server, &["--output=table", &query], true);
        assert_eq!(exit, 1);
        assert!(stderr.contains("completed; metadata output failed; do not retry"));
        assert_eq!(stderr.contains("QueryFailed"), action == Action::Put);
        assert_eq!(server.requests(), 1);
    }
    let mut fixture = Fixture::new();
    fixture.3 = true;
    let server = Server::start(vec![response("204 No Content", "", &[])]);
    let (exit, _, stderr) = invoke(&fixture, Action::Delete, &server, &["--debug"], true);
    assert_eq!(exit, 1);
    assert!(stderr.contains("status=204 bytes=0 code="));
    assert!(
        stderr.contains("delete completed; metadata output failed; do not retry the operation")
    );
    assert_eq!(server.requests(), 1);
}

#[test]
fn object_latch_denies_before_credentials_and_checks_both_environment_values() {
    let mut fixture = Fixture::new();
    let server = Server::start(vec![]);
    fixture.1.insert("GREENNODE_READ_ONLY", "true");
    fixture.1.insert("VNGCLOUD_READ_ONLY", "malformed");
    for (action, args) in [
        (Action::Put, &["--read-only"][..]),
        (Action::Get, &["--bucket="][..]),
    ] {
        let (exit, _, stderr) = invoke(&fixture, action, &server, args, true);
        assert_eq!(exit, 2);
        assert!(stderr.contains("InvalidConfig"));
        assert!(stderr.contains("VNGCLOUD_READ_ONLY"));
    }
    fixture.1.remove("VNGCLOUD_READ_ONLY");
    let (_, _, stderr) = invoke(
        &fixture,
        Action::Put,
        &server,
        &["--s3-credentials-file=never-open"],
        true,
    );
    assert!(stderr.contains("refused by GREENNODE_READ_ONLY"));
    fixture.1.remove("GREENNODE_READ_ONLY");
    fixture.1.insert("VNGCLOUD_READ_ONLY", "true");
    let (_, _, stderr) = invoke(
        &fixture,
        Action::Copy,
        &server,
        &["--s3-credentials-file=never-open"],
        true,
    );
    assert!(stderr.contains("refused by VNGCLOUD_READ_ONLY"));
    fixture.1.clear();
    let dir = fixture.0.join(".vngcloud");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("config"), "[default]\nread_only = true\n").unwrap();
    let (_, _, stderr) = invoke(
        &fixture,
        Action::Delete,
        &server,
        &["--s3-credentials-file=never-open"],
        true,
    );
    assert!(stderr.contains("ReadOnly"));
    assert_eq!(server.requests(), 0);
}

#[test]
fn missing_test_origin_fails_closed_and_rules_are_registered() {
    let fixture = Fixture::new();
    let (exit, stdout, stderr) = invoke_with(&fixture, Action::List, None, &[], true);
    assert_eq!(exit, 2);
    assert!(stdout.is_empty());
    assert!(stderr.contains("S3 test builds require a loopback TLS fixture"));
    let registry = crate::services::registered().unwrap();
    let service = registry
        .services()
        .iter()
        .find(|service| service.name == "storage")
        .unwrap();
    assert!(errors::validate_rules(service.error_rules));
    assert!(RULES.iter().all(|rule| {
        service
            .error_rules
            .iter()
            .any(|actual| actual.identity == rule.identity)
    }));
}

#[test]
fn object_credentials_refuse_symlink_mode_fifo_duplicate_and_oversize() {
    let fixture = Fixture::new();
    let server = Server::start(vec![]);
    let path = fixture.0.join("credentials");
    let private = fs::read(&path).unwrap();
    let check = || {
        let (status, stdout, stderr) = invoke(&fixture, Action::Head, &server, &[], true);
        assert_eq!(status, 3);
        assert!(stdout.is_empty());
        assert!(stderr.contains("NoCredentials"));
    };
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    check();
    fs::remove_file(&path).unwrap();
    symlink(fixture.0.join("input"), &path).unwrap();
    check();
    fs::remove_file(&path).unwrap();
    assert!(
        std::process::Command::new("/usr/bin/mkfifo")
            .arg(&path)
            .env_clear()
            .status()
            .unwrap()
            .success()
    );
    check();
    fs::remove_file(&path).unwrap();
    fs::write(
        &path,
        [private.as_slice(), b"aws_access_key_id = another-toy-key\n"].concat(),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    check();
    fs::write(&path, [private.as_slice(), &[b'#'; 16 * 1024]].concat()).unwrap();
    check();
    assert_eq!(server.requests(), 0);
}

#[test]
fn object_admission_rejects_management_flags_json_and_bad_query() {
    let fixture = Fixture::new();
    let server = Server::start(vec![]);
    for (argument, diagnostic) in [
        ("--region=hcm-3", "--region"),
        ("--project-id=project-1", "--project-id"),
        (
            r#"--cli-input-json={"Name":"toy-input"}"#,
            "unknown flag: --cli-input-json",
        ),
        ("--query=[", "--query"),
    ] {
        let (status, stdout, stderr) = invoke(&fixture, Action::Head, &server, &[argument], true);
        assert_eq!(status, 2);
        assert!(stdout.is_empty());
        assert!(stderr.contains(diagnostic));
        assert!(!stderr.contains("toy-input"));
        let error: serde_json::Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(error["error"]["code"], "InvalidUsage");
    }
    assert_eq!(server.requests(), 0);
}

#[test]
fn object_echo_redacts_signing_values_before_publication() {
    let fixture = Fixture::new();
    let canary = "toy-object-cli-secret";
    let target = format!("--destination={}/prefix-{canary}", fixture.0.display());
    for (action, body) in [(Action::Copy, COPY_XML), (Action::Get, PAYLOAD)] {
        let server = Server::start(vec![response("200 OK", body, &[])]);
        let mut args = vec![
            "--bucket=toy-object-cli-secret",
            "--key=prefix-toy-object-cli-secret",
        ];
        if action == Action::Copy {
            args.extend([
                "--source-bucket=source-toy-object-cli-secret",
                "--source-key=toy-object-cli-secret",
            ]);
        } else {
            args.push(&target);
        }
        let (status, stdout, stderr) = invoke(&fixture, action, &server, &args, true);
        assert_eq!(status, 0);
        assert!(!stdout.contains(canary) && !stderr.contains(canary));
        let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(value["Bucket"], "[redacted]");
        assert_eq!(value["Key"], "prefix-[redacted]");
        if action == Action::Copy {
            assert_eq!(value["SourceBucket"], "source-[redacted]");
            assert_eq!(value["SourceKey"], "[redacted]");
        } else {
            assert!(
                value["Destination"]
                    .as_str()
                    .is_some_and(|path| path.ends_with("prefix-[redacted]"))
            );
        }
    }
}

#[test]
fn digest_reflection_keeps_completed_transfer_diagnostic() {
    let marker_canary = "ObjectOutputWithheld";
    let canary = "9a79683964b93334";
    for (action, payload, completed) in [
        (Action::Put, "", "upload completed"),
        (Action::Get, PAYLOAD, "download completed"),
    ] {
        let fixture = Fixture::new();
        fs::write(
            fixture.0.join("credentials"),
            format!(
                "[default]\naws_access_key_id = {marker_canary}\naws_secret_access_key = {canary}\n"
            ),
        )
        .unwrap();
        let server = Server::start(vec![response("200 OK", payload, &[])]);
        let (status, stdout, stderr) = invoke(&fixture, action, &server, &[], true);
        assert!(
            [canary, marker_canary]
                .iter()
                .all(|value| !stdout.contains(value) && !stderr.contains(value))
        );
        assert_eq!(status, 1);
        assert!(stdout.is_empty());
        assert!(stderr.contains(completed) && stderr.contains("do not retry"));
        assert_eq!(server.requests(), 1);
        if action == Action::Get {
            assert!(
                fs::read_to_string(fixture.0.join("destination")).is_ok_and(|body| body == PAYLOAD)
            );
        }
    }
}

#[test]
fn duration_uses_go_fraction_rounding_and_names_its_flag() {
    let fixture = Fixture::new();
    let server = Server::start(vec![response("200 OK", "", &[])]);
    assert_eq!(
        invoke(
            &fixture,
            Action::Head,
            &server,
            &["--transfer-timeout=0.99999999999999999s"],
            true
        )
        .0,
        0
    );
    assert_eq!(server.requests(), 1);
    for input in [
        "--transfer-timeout=toy-invalid-duration",
        "--transfer-timeout=",
        "--transfer-timeout",
    ] {
        let (status, _, stderr) = invoke(&fixture, Action::Head, &server, &[input], true);
        assert_eq!(status, 2);
        assert!(stderr.contains("--transfer-timeout"));
        assert!(!stderr.contains("toy-invalid-duration"));
    }
    assert_eq!(server.requests(), 1);
}

#[test]
fn withheld_metadata_distinguishes_successful_operations_from_an_unpublished_get() {
    let marker_canary = "ObjectOutputWithheld";
    for (action, payload, status, canary, completion) in [
        (
            Action::Copy,
            COPY_XML,
            "200 OK",
            "VersionID",
            "copy completed",
        ),
        (
            Action::List,
            PAGE,
            "200 OK",
            "CommonPrefixes",
            "list-objects completed",
        ),
        (
            Action::Head,
            "",
            "200 OK",
            "VersionID",
            "head-object completed",
        ),
        (
            Action::Delete,
            "",
            "204 No Content",
            "VersionID",
            "delete completed",
        ),
        (
            Action::Get,
            PAYLOAD,
            "200 OK",
            "ContentLength",
            "before file publication",
        ),
    ] {
        let fixture = Fixture::new();
        fs::write(
            fixture.0.join("credentials"),
            format!(
                "[default]\naws_access_key_id = {marker_canary}\naws_secret_access_key = {canary}\n"
            ),
        )
        .unwrap();
        let server = Server::start(vec![response(status, payload, &[])]);
        let (exit, stdout, stderr) = invoke(&fixture, action, &server, &[], true);
        assert!(
            [canary, marker_canary]
                .iter()
                .all(|value| !stdout.contains(value) && !stderr.contains(value))
        );
        assert_eq!(exit, 1);
        assert!(stdout.is_empty());
        assert!(stderr.contains("OutputWithheld") && stderr.contains(completion));
        assert_eq!(stderr.contains("do not retry"), action != Action::Get);
        assert!(!fixture.0.join("destination").exists());
        assert_eq!(server.requests(), 1);
    }
}
