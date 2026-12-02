use std::process::{Command, Output};

struct Home(std::path::PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Home {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let home = std::env::temp_dir().join(format!(
            "greennode-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&home).expect("create temporary home");
        Self(home)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_greennode"));
        command
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0);
        command
    }
}

fn greennode<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Output {
    Home::new()
        .command()
        .args(args)
        .output()
        .expect("the greennode binary runs")
}

#[test]
fn version_command_prints_the_crate_version() {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    };
    for args in [&["version"][..], &["--version"], &["-v"]] {
        let output = greennode(args);
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("greennode {} {os}/{arch}\n", env!("CARGO_PKG_VERSION"))
        );
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn unknown_command_exits_2_and_keeps_stdout_empty() {
    for args in [
        &["no-such-command"][..],
        &["version", "extra"],
        &["--read-only=private-canary", "version"],
    ] {
        let output = greennode(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let doc: serde_json::Value =
            serde_json::from_slice(&output.stderr).expect("one JSON error");
        assert_eq!(doc["error"]["code"], "InvalidUsage");
        assert!(
            doc["error"]["message"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert_eq!(output.stderr.iter().filter(|&&c| c == b'\n').count(), 1);
        let stderr = String::from_utf8(output.stderr).unwrap();
        for secret in ["no-such-command", "extra", "private-canary"] {
            assert!(!stderr.contains(secret));
        }
        assert!(stderr.starts_with("{\"error\":{\"code\":\"InvalidUsage\",\"message\":"));
    }
}

#[test]
fn unknown_flags_report_the_name_without_the_value() {
    for (args, message) in [
        (
            &["version", "--nope=private-canary"][..],
            "unknown flag: --nope",
        ),
        (
            &["version", "-xprivate-canary"],
            "greennode version: invalid flag or flag value",
        ),
        (
            &["version", "-x"],
            "greennode version: invalid flag or flag value",
        ),
        (
            &["version", "-!"],
            "greennode version: invalid flag or flag value",
        ),
        (&["-!"], "greennode: invalid flag or flag value"),
        (
            &["version", "-!", "--", "--private-canary"],
            "greennode version: invalid flag or flag value",
        ),
        (
            &["version", "--nope=private-canary", "--", "--private-canary"],
            "unknown flag: --nope",
        ),
        (
            &["version", "--", "--private-canary"],
            "unknown argument or flag",
        ),
    ] {
        let output = greennode(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-canary"));
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], "InvalidUsage");
        assert_eq!(error["error"]["message"], message);
    }
}

#[test]
fn malformed_flags_keep_the_command_path_without_echoing_values() {
    for (case, (args, path)) in [
        (&["-x", "toy-canary", "version"][..], "greennode version"),
        (&["version", "-x", "toy-canary"], "greennode version"),
        (&["-xtoy-canary", "version"], "greennode version"),
        (&["version", "-xtoy-canary"], "greennode version"),
        (&["-x=toy-canary", "version"], "greennode version"),
        (&["version", "-x=toy-canary"], "greennode version"),
        (&["---bad", "toy-canary", "version"], "greennode version"),
        (&["version", "---bad", "toy-canary"], "greennode version"),
        (&["-x", "version"], "greennode"),
        (&["--help", "version", "-xtoy-canary"], "greennode"),
        (
            &["configure", "-x", "toy-canary", "get", "region"],
            "greennode configure get",
        ),
        (&["---bad=toy-canary", "version"], "greennode version"),
        (&["version", "---bad=toy-canary"], "greennode version"),
        (
            &[
                "---bad=toy-canary",
                "--profile",
                "version",
                "configure",
                "get",
                "region",
            ],
            "greennode configure get",
        ),
        (
            &["configure", "---bad=toy-canary", "get", "region"],
            "greennode configure get",
        ),
        (
            &["---bad=toy-canary", "--read-only", "version"],
            "greennode version",
        ),
        (&["---bad=toy-canary", "--", "version"], "greennode"),
    ]
    .into_iter()
    .enumerate()
    {
        let output = greennode(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("toy-canary"));
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], "InvalidUsage");
        assert_eq!(
            error["error"]["message"],
            format!("{path}: invalid flag or flag value"),
            "case {case}"
        );
    }
}

#[cfg(unix)]
#[test]
fn malformed_short_flag_omits_the_unparseable_token() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let output = greennode(&[OsStr::new("version"), OsStr::from_bytes(b"-\xfftoy-tail")]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("toy-tail"));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "InvalidUsage");
    assert_eq!(
        error["error"]["message"],
        "greennode version: invalid flag or flag value"
    );
}

#[test]
fn object_query_failure_omits_the_expression() {
    let output = greennode(&[
        "storage",
        "list-objects",
        "--bucket",
        "bucket",
        "--s3-region",
        "HCM04",
        "--s3-credentials-file",
        "unused",
        "--query",
        "['toy-query'] x",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("toy-query"));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "InvalidUsage");
    assert_eq!(
        error["error"]["message"],
        "--query is not a valid JMESPath expression"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn object_write_read_only_refusal_omits_the_profile() {
    let home = Home::new();
    let directory = home.0.join(".greennode");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(
        directory.join("config"),
        "[profile toy-object-profile]
read_only = true
",
    )
    .unwrap();
    let output = home
        .command()
        .args([
            "--profile",
            "toy-object-profile",
            "storage",
            "delete-object",
            "--yes",
            "--bucket",
            "bucket",
            "--key",
            "toy-object-key",
            "--s3-region",
            "HCM04",
            "--s3-credentials-file",
            "unused",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains("toy-object-profile") && !stderr.contains("toy-object-key"));
    let error: serde_json::Value = serde_json::from_str(&stderr).unwrap();
    assert_eq!(error["error"]["code"], "ReadOnly");
    assert_eq!(
        error["error"]["message"],
        "read-only: refused by read_only in profile"
    );
}

#[test]
fn clustered_exporter_help_stays_hidden() {
    let output = greennode(&["__command-inventory", "-hh"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("__command-inventory"));
}

#[test]
fn clustered_help_does_not_bypass_validation_or_reveal_exporter() {
    for args in [&["-vh", "--nope"][..], &["__command-inventory", "-hh"]] {
        let output = greennode(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("__command-inventory"));
    }
    assert!(greennode(&["-h"]).status.success());
}

#[test]
fn hidden_inventory_has_no_public_help() {
    for args in [
        &["help", "__command-inventory"][..],
        &["__command-inventory", "--help"],
    ] {
        let output = greennode(args);
        assert!(output.stdout.is_empty());
        assert_eq!(output.status.code(), Some(2));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("__command-inventory"));
    }
    let output = greennode(&["--help"]);
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("__command-inventory"));
}

#[test]
fn shipped_commands_match_registry() {
    let output = greennode(&["__command-inventory"]);
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        include_bytes!("parity/shipped-commands.json")
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn version_help_includes_full_path_and_globals() {
    for args in [&["version", "-h"][..], &["help", "version"]] {
        let output = greennode(args);
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("Usage: greennode version"), "{text}");
        assert!(text.contains("--profile"), "{text}");
    }
}

#[test]
fn explicit_help_for_the_help_command_displays_its_own_usage() {
    let expected = greennode(&["help", "help"]);
    assert!(expected.status.success());
    let output = greennode(&["help", "--help"]);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, expected.stdout);
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: greennode help"));
}

#[cfg(unix)]
#[test]
fn gen_docs_refuses_symlinked_directories_and_pages_before_writing() {
    use std::fs;
    use std::os::unix::fs::symlink;

    let home =
        Home(std::env::temp_dir().join(format!("greennode-wiki-test-{}", std::process::id())));
    let external = home.0.join("external");
    let wiki = home.0.join("wiki");
    fs::create_dir_all(&external).unwrap();
    fs::create_dir(&wiki).unwrap();
    let directory_link = home.0.join("directory-link");
    symlink(&external, &directory_link).unwrap();
    let target = external.join("missing");
    symlink(&target, wiki.join("CLI-Volume.md")).unwrap();

    for destination in [directory_link.join("pages"), wiki.clone()] {
        let output = greennode(&[std::ffi::OsStr::new("gen-docs"), destination.as_os_str()]);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
    }
    assert!(!target.exists());
    assert!(!external.join("pages").exists());
    assert_eq!(fs::read_dir(wiki).unwrap().count(), 1);
}

fn wiki_destination() -> Home {
    let home = Home(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("greennode-wiki-{:016x}", getrandom::u64().unwrap())),
    );
    std::fs::create_dir(&home.0).unwrap();
    home
}

#[test]
fn gen_docs_refuses_a_hard_link_before_writing_any_page() {
    use std::fs;

    let home = wiki_destination();
    let external = home.0.join("outside");
    let wiki = home.0.join("wiki");
    fs::create_dir(&wiki).unwrap();
    let index = wiki.join("CLI.md");
    fs::write(&index, b"current").unwrap();
    fs::write(&external, b"outside-file-canary").unwrap();
    fs::hard_link(&external, wiki.join("CLI-Volume.md")).unwrap();

    let output = greennode(&[std::ffi::OsStr::new("gen-docs"), wiki.as_os_str()]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(fs::read(index).unwrap(), b"current");
    assert_eq!(fs::read(external).unwrap(), b"outside-file-canary");
}

#[test]
fn gen_docs_publishes_a_new_inode_without_changing_an_open_page() {
    use std::fs;
    use std::io::Read;

    let wiki = wiki_destination();
    let index = wiki.0.join("CLI.md");
    fs::write(&index, b"old index").unwrap();
    let mut original = fs::File::open(&index).unwrap();
    let output = greennode(&[std::ffi::OsStr::new("gen-docs"), wiki.0.as_os_str()]);
    assert!(output.status.success());
    let mut contents = Vec::new();
    original.read_to_end(&mut contents).unwrap();
    assert!(contents == b"old index");
    assert_ne!(fs::read(&index).unwrap(), b"old index");
}

#[test]
fn gen_docs_canonicalizes_marked_page_names_in_one_run() {
    use std::fs;

    let wiki = wiki_destination();
    for name in ["CLI-volume.md", "cli.md"] {
        fs::write(
            wiki.0.join(name),
            b"<!-- Code generated by greennode gen-docs. DO NOT EDIT. -->\nold",
        )
        .unwrap();
    }
    let output = greennode(&[std::ffi::OsStr::new("gen-docs"), wiki.0.as_os_str()]);
    assert!(output.status.success());
    let filenames: Vec<_> = fs::read_dir(&wiki.0)
        .unwrap()
        .map(|result| result.unwrap().file_name())
        .collect();
    for (canonical, alias) in [("CLI-Volume.md", "CLI-volume.md"), ("CLI.md", "cli.md")] {
        assert!(filenames.iter().any(|name| name == canonical));
        assert!(!filenames.iter().any(|name| name == alias));
    }
}

#[test]
fn gen_docs_preserves_an_unmarked_conflicting_case_alias() {
    use std::fs;

    let wiki = wiki_destination();
    let manual = wiki.0.join("CLI-volume.md");
    fs::write(&manual, b"manual").unwrap();
    let output = greennode(&[std::ffi::OsStr::new("gen-docs"), wiki.0.as_os_str()]);
    assert_eq!(output.status.code(), Some(2));
    assert!(fs::read(manual).unwrap() == b"manual");
    assert_eq!(fs::read_dir(&wiki.0).unwrap().count(), 1);
}

#[test]
fn nat_create_help_includes_the_vpc_warning_and_recovery_steps() {
    let output = greennode(&["network", "create-nat-instance", "--help"]);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let help = String::from_utf8(output.stdout).unwrap();
    for text in [
        "Use a disposable VPC for testing; never test in a production VPC.",
        "Do not repeat create while purchase or renewal is unresolved.",
        "Input type: *float64; required (may be supplied via --cli-input-json)",
    ] {
        assert!(help.contains(text), "missing help text {text}");
    }
}

#[test]
fn no_arguments_print_help() {
    let output = greennode::<&str>(&[]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Command-line access to GreenNode"));
    assert!(output.stderr.is_empty());
}

#[test]
fn boolean_global_flags_accept_optional_equals_values() {
    for flag in ["yes", "read-only", "debug"] {
        for value in ["", "=true", "=false"] {
            let arg = format!("--{flag}{value}");
            for args in [vec![arg.as_str(), "version"], vec!["version", arg.as_str()]] {
                assert!(greennode(&args).status.success(), "{args:?}");
            }
        }
        for args in [
            vec![format!("--{flag}=invalid"), "version".into()],
            vec!["version".into(), format!("--{flag}=invalid")],
            vec![format!("--{flag}"), "false".into(), "version".into()],
            vec!["version".into(), format!("--{flag}"), "false".into()],
        ] {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let output = greennode(&refs);
            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.is_empty());
        }
    }
}

#[test]
fn unknown_flags_are_rejected_even_with_help() {
    for args in [
        &["--help", "--nope"][..],
        &["--nope", "--help"],
        &["version", "--help", "----nope"],
        &["version", "--nope", "--help"],
    ] {
        let output = greennode(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn globals_work_on_both_sides_of_version() {
    for flag in [
        "--profile=x",
        "--region=x",
        "--project-id=x",
        "--output=json",
        "--query=x",
        "--yes",
        "--read-only",
        "--debug",
    ] {
        for args in [vec![flag, "version"], vec!["version", flag]] {
            assert!(greennode(&args).status.success(), "{args:?}");
        }
    }
}

#[test]
fn billing_missing_budget_uuid_is_usage_error() {
    let output = greennode(&["billing", "get-budget"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"{\"error\":{\"code\":\"InvalidUsage\",\"message\":\"--budget-uuid is required\"}}\n"
    );
}

#[test]
fn billing_missing_credentials_exits_three() {
    let output = greennode(&["billing", "list-budgets", "--region", "hcm-3"]);
    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty());
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "NoCredentials");
}

const STORAGE_PROJECT_REQUIRED: &[u8] =
    include_bytes!("fixtures/storage/project-id-required.stderr.golden");
const GLB_PROJECT_REQUIRED: &[u8] =
    include_bytes!("fixtures/globalloadbalancer/project-id-required.stderr.golden");

fn assert_project_required(args: &[&str], expected: &[u8]) {
    assert_project_required_output(greennode(args), expected, &format!("{args:?}"));
}

fn assert_project_required_output(output: Output, expected: &[u8], case: &str) {
    assert_eq!(output.status.code(), Some(2), "{case}");
    assert!(output.stdout.is_empty(), "{case}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        std::str::from_utf8(expected).unwrap(),
        "{case}"
    );
}

#[test]
fn storage_s3_key_list_requires_global_project_id() {
    assert_project_required(&["storage", "list-s3-keys"], STORAGE_PROJECT_REQUIRED);
}

#[test]
fn storage_project_deletion_requires_global_project_id_before_read_only() {
    assert_project_required(
        &["--read-only", "storage", "delete-project"],
        STORAGE_PROJECT_REQUIRED,
    );
}

#[test]
fn storage_s3_key_writes_require_global_project_id_before_read_only() {
    for command in ["attach-s3-key", "delete-s3-key", "detach-s3-key"] {
        assert_project_required(
            &["--read-only", "storage", command],
            STORAGE_PROJECT_REQUIRED,
        );
    }
}

#[test]
fn storage_s3_key_creation_requires_global_project_id_before_destination_check() {
    assert_project_required(
        &[
            "--read-only",
            "storage",
            "create-s3-key",
            "--secret-file",
            "missing-parent/key-material",
        ],
        STORAGE_PROJECT_REQUIRED,
    );
}

#[test]
fn storage_project_auto_renew_requires_global_project_id_before_guards() {
    assert_project_required(
        &["storage", "get-project-auto-renew"],
        STORAGE_PROJECT_REQUIRED,
    );
    for extra in [&[][..], &["--enabled=true"][..]] {
        let mut args = vec!["--read-only", "storage", "put-project-auto-renew"];
        args.extend_from_slice(extra);
        assert_project_required(&args, STORAGE_PROJECT_REQUIRED);
    }
}

#[test]
fn storage_principal_creation_requires_global_project_id_before_read_only() {
    assert_project_required(
        &["--read-only", "storage", "ensure-service-account-principal"],
        STORAGE_PROJECT_REQUIRED,
    );
}

#[test]
fn global_load_balancer_child_creation_requires_global_project_id_before_consent() {
    for command in ["create-pool", "create-listener"] {
        assert_project_required(&["globalloadbalancer", command], GLB_PROJECT_REQUIRED);
        assert_project_required(
            &["--read-only", "--yes", "globalloadbalancer", command],
            GLB_PROJECT_REQUIRED,
        );
    }
}

#[test]
fn configured_project_ids_do_not_satisfy_the_global_project_binding() {
    let home = Home::new();
    for variable in ["GREENNODE_PROJECT_ID", "VNGCLOUD_PROJECT_ID"] {
        let output = home
            .command()
            .args(["storage", "list-s3-keys"])
            .env(variable, "configured-project")
            .output()
            .unwrap();
        assert_project_required_output(output, STORAGE_PROJECT_REQUIRED, variable);
    }

    let directory = home.0.join(".greennode");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(
        directory.join("config"),
        "[profile project-check]\nregion = hcm-3\nproject_id = configured-project\n",
    )
    .unwrap();
    let output = home
        .command()
        .args(["--profile", "project-check", "storage", "list-s3-keys"])
        .output()
        .unwrap();
    assert_project_required_output(output, STORAGE_PROJECT_REQUIRED, "profile project_id");
}

#[test]
fn project_binding_precedes_query_and_output_validation() {
    for (flag, invalid) in [("--query", "["), ("--output", "invalid")] {
        assert_project_required(
            &[flag, invalid, "storage", "list-s3-keys"],
            STORAGE_PROJECT_REQUIRED,
        );
    }
}

#[test]
fn project_binding_precedes_environment_read_only() {
    let home = Home::new();
    for variable in ["GREENNODE_READ_ONLY", "VNGCLOUD_READ_ONLY"] {
        let output = home
            .command()
            .args(["--yes", "storage", "delete-project"])
            .env(variable, "true")
            .output()
            .unwrap();
        assert_project_required_output(output, STORAGE_PROJECT_REQUIRED, variable);
    }
}

#[test]
fn global_project_binding_accepts_json_when_the_flag_is_empty() {
    let output = greennode(&[
        "--read-only",
        "--yes",
        "--project-id=",
        "globalloadbalancer",
        "create-pool",
        "--cli-input-json",
        r#"{"BackendProjectID":"project-1"}"#,
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "ReadOnly");
}

#[cfg(unix)]
#[test]
fn invalid_utf8_inline_json_exits_2_before_any_request() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let output = greennode(&[
        OsStr::new("pricing"),
        OsStr::new("estimate"),
        OsStr::new("--cli-input-json"),
        OsStr::from_bytes(b"{\"Servers\":\"a\xff\xfeb\"}"),
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let doc: serde_json::Value = serde_json::from_slice(&output.stderr).expect("one JSON error");
    assert_eq!(doc["error"]["code"], "InvalidUsage");
}
