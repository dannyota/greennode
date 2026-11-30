use std::process::{Command, Output};

struct Home(std::path::PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn greennode<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Output {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let home = std::env::temp_dir().join(format!(
        "greennode-cli-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&home).expect("create temporary home");
    let home = Home(home);
    Command::new(env!("CARGO_BIN_EXE_greennode"))
        .args(args)
        .env_clear()
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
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
