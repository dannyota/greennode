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
        &["version", "--nope"],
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
        for secret in ["no-such-command", "--nope", "extra", "private-canary"] {
            assert!(!stderr.contains(secret));
        }
        assert!(stderr.starts_with("{\"error\":{\"code\":\"InvalidUsage\",\"message\":"));
    }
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
