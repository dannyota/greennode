use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    sync::Arc,
};

use greennode_sdk::{
    ConfigOptions, ConfigSource, SystemClock,
    testing::{self, Response, Server},
};

use super::*;

const PAYLOAD: &str = "sample object\n";
const PAGE: &str = concat!(
    "<ListBucketResult><EncodingType>url</EncodingType><IsTruncated>true</IsTruncated>",
    "<NextContinuationToken>opaque+=</NextContinuationToken><MaxKeys>10</MaxKeys>",
    "<Contents><Key>archives%2Fa%2Bb</Key><Size>14</Size><ETag>&quot;tag&quot;</ETag><LastModified>2026-01-02T03:04:05Z</LastModified><StorageClass>STANDARD</StorageClass></Contents>",
    "<CommonPrefixes><Prefix>archives%2Fnext%2F</Prefix></CommonPrefixes></ListBucketResult>"
);
const COPY_XML: &str = "<CopyObjectResult><ETag>&quot;tag&quot;</ETag><LastModified>2026-01-02T03:04:05Z</LastModified></CopyObjectResult>";

struct Fixture(
    PathBuf,
    BTreeMap<&'static str, &'static str>,
    Arc<dyn greennode_sdk::Clock>,
    bool,
    bool,
);

struct BrokenOutput;
impl Write for BrokenOutput {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "greennode-object-test-{:016x}",
            getrandom::u64().unwrap()
        ));
        fs::create_dir(&path).unwrap();
        let creds = path.join("credentials");
        fs::write(&creds, b"[default]\naws_access_key_id = toy-object-cli-access\naws_secret_access_key = toy-object-cli-secret\n").unwrap();
        fs::set_permissions(&creds, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(path.join("input"), PAYLOAD).unwrap();
        Self(path, BTreeMap::new(), Arc::new(SystemClock), false, false)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl ConfigSource for Fixture {
    fn var_os(&self, name: &OsStr) -> Option<OsString> {
        (name == "TMPDIR")
            .then(|| self.0.as_os_str().to_owned())
            .or_else(|| self.1.get(name.to_str()?).map(OsString::from))
    }
    fn home_dir(&self) -> Option<PathBuf> {
        Some(self.0.clone())
    }
}

fn response(status: &str, body: &str, headers: &[(&str, &str)]) -> Response {
    let mut headers: Vec<_> = headers
        .iter()
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect();
    if !headers
        .iter()
        .any(|(name, _): &(String, String)| name == "Content-Length")
        && !status.starts_with("204")
    {
        headers.push(("Content-Length".into(), body.len().to_string()));
    }
    Response::Http {
        status: status.into(),
        headers,
        body: body.as_bytes().to_vec(),
    }
}

fn operation(action: Action) -> &'static Operation {
    match action {
        Action::List => &LIST,
        Action::Head => &HEAD,
        Action::Get => &GET,
        Action::Put => &PUT,
        Action::Copy => &COPY,
        Action::Delete => &DELETE,
    }
}

fn invoke(
    fixture: &Fixture,
    action: Action,
    server: &Server,
    args: &[&str],
    defaults: bool,
) -> (u8, String, String) {
    invoke_with(fixture, action, Some(server), args, defaults)
}

fn invoke_with(
    fixture: &Fixture,
    action: Action,
    server: Option<&Server>,
    args: &[&str],
    defaults: bool,
) -> (u8, String, String) {
    let operation = operation(action);
    let mut flags = vec![
        "greennode".to_owned(),
        "storage".to_owned(),
        operation.name.to_owned(),
        "--s3-region=HCM04".into(),
        "--bucket=bucket-1".into(),
        format!(
            "--s3-credentials-file={}",
            fixture.0.join("credentials").display()
        ),
    ];
    if action != Action::List {
        flags.push("--key=archives/a+b".into());
    }
    match action {
        Action::List => flags.extend(["--delimiter=/".into(), "--max-keys=10".into()]),
        Action::Get => flags.push(format!(
            "--destination={}",
            fixture.0.join("destination").display()
        )),
        Action::Put => flags.push(format!("--body={}", fixture.0.join("input").display())),
        Action::Copy => {
            flags.extend([
                "--source-bucket=source-1".into(),
                "--source-key=source/a+b".into(),
            ]);
            if defaults {
                flags.extend(["--replace".into(), "--yes".into()]);
            }
        }
        Action::Delete if defaults => flags.push("--yes".into()),
        _ => {}
    }
    flags.extend(args.iter().map(|value| (*value).to_owned()));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut stdin = std::io::empty();
    let (context, _) = RequestContext::new();
    let invocation = Invocation {
        args: flags.into_iter().map(OsString::from).collect(),
        source: fixture,
        config_options: ConfigOptions::default(),
        stdin: &mut stdin,
        stdout: if fixture.3 {
            &mut BrokenOutput
        } else {
            &mut stdout
        },
        stderr: &mut stderr,
        stdin_terminal: false,
        stdout_terminal: false,
        stderr_terminal: false,
        clock: fixture.2.clone(),
        context: &context,
    };
    let status = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let cli = crate::cli::run_invocation(invocation);
            let run = async {
                if fixture.4 {
                    transfer::FAILURE_FILE
                        .scope(fixture.0.join("input"), cli)
                        .await
                } else {
                    cli.await
                }
            };
            if let Some(server) = server {
                LOOPBACK_FIXTURE
                    .scope(testing::ObjectFixture::new(server), run)
                    .await
            } else {
                run.await
            }
        });
    (
        (0..=4)
            .find(|code| std::process::ExitCode::from(*code) == status)
            .unwrap(),
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

fn golden(name: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/storage")
            .join(format!("{name}.golden")),
    )
    .unwrap()
}

#[test]
fn six_commands_match_go_in_json_table_and_text() {
    for action in [
        Action::List,
        Action::Head,
        Action::Get,
        Action::Put,
        Action::Copy,
        Action::Delete,
    ] {
        for format in ["json", "table", "text"] {
            let fixture = Fixture::new();
            let reply = match action {
                Action::List => response("200 OK", PAGE, &[]),
                Action::Head => response(
                    "200 OK",
                    "",
                    &[
                        ("Content-Length", "14"),
                        ("ETag", "\"tag\""),
                        ("Content-Type", "application/octet-stream"),
                        ("Last-Modified", "Fri, 02 Jan 2026 03:04:05 GMT"),
                        ("x-amz-meta-label", "archive"),
                        ("x-amz-version-id", "version-1"),
                        ("x-amz-server-side-encryption", "AES256"),
                    ],
                ),
                Action::Get => response("200 OK", PAYLOAD, &[("ETag", "\"tag\"")]),
                Action::Put => response("200 OK", "", &[("ETag", "\"tag\"")]),
                Action::Copy => response(
                    "200 OK",
                    COPY_XML,
                    &[
                        ("x-amz-copy-source-version-id", "source-1"),
                        ("x-amz-version-id", "version-1"),
                        ("x-amz-server-side-encryption", "AES256"),
                    ],
                ),
                Action::Delete => response(
                    "204 No Content",
                    "",
                    &[
                        ("x-amz-version-id", "version-1"),
                        ("x-amz-delete-marker", "true"),
                    ],
                ),
            };
            let server = Server::start(vec![reply]);
            let (status, stdout, stderr) =
                invoke(&fixture, action, &server, &["--output", format], true);
            assert_eq!(status, 0, "{} {format}: {stderr}", operation(action).name);
            assert!(stderr.is_empty());
            let destination = fixture.0.join("destination");
            let expected = golden(&format!("{}.{format}", operation(action).name));
            assert_eq!(
                normalize_destination(&stdout, destination.to_str().unwrap(), format),
                expected
            );
            assert_eq!(server.requests(), 1);
            if action == Action::Get {
                assert!(fs::read_to_string(&destination).is_ok_and(|body| body == PAYLOAD));
                assert_eq!(
                    fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            if action == Action::Put {
                assert!(server.bodies()[0] == PAYLOAD.as_bytes());
            }
        }
    }
}

#[test]
fn six_commands_match_go_error_envelopes() {
    for (action, name, status, reply, args, defaults) in [
        (
            Action::List,
            "missing-credentials",
            3,
            None,
            &["--s3-credentials-file=never-open"][..],
            true,
        ),
        (
            Action::List,
            "invalid-page",
            1,
            Some(response("200 OK", "<ListBucketResult/>", &[])),
            &[],
            true,
        ),
        (
            Action::Head,
            "head-not-found",
            4,
            Some(response("404 Not Found", "", &[])),
            &[],
            true,
        ),
        (
            Action::Copy,
            "copy-unconfirmed",
            1,
            Some(response("200 OK", "<CopyObjectResult/>", &[])),
            &[],
            true,
        ),
        (
            Action::Delete,
            "delete-unconfirmed",
            1,
            Some(response("503 Service Unavailable", "", &[])),
            &[],
            true,
        ),
        (
            Action::Get,
            "get-over-limit",
            1,
            Some(response("200 OK", PAYLOAD, &[])),
            &["--max-download-bytes=13"],
            true,
        ),
        (
            Action::Put,
            "put-exists",
            1,
            Some(response("412 Precondition Failed", "", &[])),
            &[],
            true,
        ),
        (
            Action::Put,
            "put-unconfirmed",
            1,
            Some(response("200 OK", "unexpected", &[])),
            &[],
            true,
        ),
        (Action::Put, "read-only", 2, None, &["--read-only"], true),
        (Action::Copy, "copy-consent", 2, None, &[], false),
        (Action::Delete, "delete-consent", 2, None, &[], false),
        (
            Action::List,
            "completed-query",
            1,
            Some(response("200 OK", PAGE, &[])),
            &["--query=length(`null`)"],
            true,
        ),
    ] {
        let fixture = Fixture::new();
        let sent = usize::from(reply.is_some());
        let server = Server::start(reply.into_iter().collect());
        let (code, stdout, stderr) = invoke(&fixture, action, &server, args, defaults);
        assert_eq!(code, status, "{name}: {stderr}");
        assert!(stdout.is_empty());
        assert_eq!(stderr, golden(&format!("object-{name}.stderr")), "{name}");
        assert_eq!(server.requests(), sent);
        assert!(!fixture.0.join("destination").exists());
    }
}

#[test]
fn download_refuses_symlinks_and_leaves_existing_file_on_incomplete_response() {
    let fixture = Fixture::new();
    let destination = fixture.0.join("destination");
    let input = fixture.0.join("input");
    symlink(&input, &destination).unwrap();
    let server = Server::start(vec![Response::RawClose(
        b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\nabc".to_vec(),
    )]);
    assert_eq!(
        invoke(
            &fixture,
            Action::Get,
            &server,
            &["--replace", "--yes"],
            true
        )
        .0,
        2
    );
    assert_eq!(server.requests(), 0);
    fs::remove_file(&destination).unwrap();
    fs::write(&destination, "existing").unwrap();
    let (status, _, stderr) = invoke(
        &fixture,
        Action::Get,
        &server,
        &["--replace", "--yes"],
        true,
    );
    assert_eq!(status, 1);
    assert!(stderr.contains("IncompleteObject"));
    assert!(fs::read_to_string(&destination).is_ok_and(|body| body == "existing"));
    assert!(!fs::read_dir(&fixture.0).unwrap().flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with(".vngcloud-object-")
    }));
}

#[test]
fn explicit_profile_validation_blocks_credentials_and_body_access() {
    let fixture = Fixture::new();
    let server = Server::start(vec![]);
    let opts = ["--profile=missing", "--s3-credentials-file=never-open"];
    let (exit, _, stderr) = invoke(&fixture, Action::List, &server, &opts, true);
    assert_eq!(exit, 2);
    assert!(stderr.contains("named object profile is absent from config"));
    let dir = fixture.0.join(".greennode");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("config"), "[default]\nread_only = malformed\n").unwrap();
    let (exit, _, stderr) = invoke(
        &fixture,
        Action::Head,
        &server,
        &["--s3-credentials-file=never-open"],
        true,
    );
    assert_eq!(exit, 2);
    assert!(stderr.contains("read_only"));
    assert_eq!(server.requests(), 0);
}

fn normalize_destination(output: &str, path: &str, format: &str) -> String {
    const MARKER: &str = "@destination@";
    let output = output.replace(path, MARKER);
    if format != "table" || !output.contains(MARKER) {
        return output;
    }
    output
        .split('\n')
        .map(|line| {
            if line.starts_with('+') {
                let mut cells: Vec<_> = line.split('+').map(str::to_owned).collect();
                cells[3] = "-".repeat(MARKER.len() + 2);
                cells.join("+")
            } else if line.starts_with('|') {
                let mut cells: Vec<_> = line.split('|').map(str::to_owned).collect();
                cells[3] = format!(" {:width$} ", cells[3].trim(), width = MARKER.len());
                cells.join("|")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

mod safety;
