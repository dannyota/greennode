use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use clap::Arg;

use greennode::{
    cli::{command_with_registry, help_command},
    services::{Registry, registered},
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Help {
    summary: String,
    flags: BTreeMap<String, String>,
    cli_long: String,
    wiki_notes: Option<String>,
}

#[derive(Deserialize)]
struct NoteException {
    commands: Vec<String>,
    reason: String,
    baseline: String,
    greennode: String,
}

#[derive(Deserialize)]
struct Exceptions {
    tool_name_reason: String,
    help_flag_reason: String,
    summary_reason: String,
    added_summaries: BTreeMap<String, String>,
    external_links_reason: String,
    external_links: BTreeSet<String>,
    notes: Vec<NoteException>,
}

fn tool_names(text: &str) -> String {
    text.replace("vngcloud", "greennode")
        .replace("VNGCLOUD_", "GREENNODE_")
}

fn apply_exceptions(baseline: &mut BTreeMap<String, Help>, exceptions: Exceptions) {
    for reason in [
        exceptions.tool_name_reason,
        exceptions.help_flag_reason,
        exceptions.summary_reason,
        exceptions.external_links_reason,
    ] {
        assert!(!reason.trim().is_empty());
    }
    for (path, summary) in exceptions.added_summaries {
        let help = baseline.get_mut(&path).unwrap();
        assert!(help.summary.is_empty(), "stale summary addition for {path}");
        assert!(!summary.is_empty(), "empty summary addition for {path}");
        if !help.cli_long.is_empty() {
            help.cli_long = format!("{summary}\n\n{}", help.cli_long);
        }
        help.summary = summary;
    }
    for exception in exceptions.notes {
        assert!(!exception.reason.trim().is_empty());
        assert!(!exception.commands.is_empty());
        assert_ne!(exception.baseline, exception.greennode);
        for path in exception.commands {
            let help = baseline.get_mut(&path).unwrap();
            let mut used = false;
            for notes in std::iter::once(&mut help.cli_long).chain(help.wiki_notes.as_mut()) {
                let count = notes.matches(&exception.baseline).count();
                assert!(
                    count <= 1,
                    "ambiguous note exception for {path}: {}",
                    exception.reason
                );
                if count == 1 {
                    used = true;
                    *notes = notes.replace(&exception.baseline, &exception.greennode);
                }
            }
            assert!(
                used,
                "stale note exception for {path}: {}",
                exception.reason
            );
        }
    }
    for (path, help) in baseline.iter_mut() {
        help.summary = tool_names(&help.summary);
        help.cli_long = tool_names(&help.cli_long);
        help.wiki_notes = help.wiki_notes.as_deref().map(tool_names);
        let description = help.flags.get_mut("help").unwrap();
        normalize_help_flag(path, description);
        for description in help.flags.values_mut() {
            *description = tool_names(description);
        }
    }
    for link in exceptions.external_links {
        let from = format!("]({link})");
        let to = format!("](https://github.com/dannyota/vngcloud/blob/v1.8.7/docs/wiki/{link})");
        let mut used = false;
        for help in baseline.values_mut() {
            for notes in std::iter::once(&mut help.cli_long).chain(help.wiki_notes.as_mut()) {
                if notes.contains(&from) {
                    *notes = notes.replace(&from, &to);
                    used = true;
                }
            }
        }
        assert!(used, "stale external link exception for {link}");
    }
}

fn command_path(path: &str) -> Vec<&str> {
    path.split_ascii_whitespace()
        .skip(1)
        .take_while(|part| !part.starts_with('-'))
        .collect()
}

fn normalize_help_flag(path: &str, description: &mut String) {
    let parts = command_path(path);
    let go_name = parts.last().copied().unwrap_or("vngcloud");
    assert_eq!(
        description,
        &format!("help for {go_name}"),
        "unexpected Cobra description for {path}"
    );
    *description = "Print help".into();
}

fn flag_description(arg: &Arg, long: bool) -> String {
    let (first, second) = if long {
        (arg.get_long_help(), arg.get_help())
    } else {
        (arg.get_help(), arg.get_long_help())
    };
    first
        .or(second)
        .map(ToString::to_string)
        .unwrap_or_default()
}

struct Wiki(PathBuf);

impl Wiki {
    fn generate() -> Self {
        let dir = Self(
            fs::canonicalize(std::env::temp_dir())
                .unwrap()
                .join(format!(
                    "greennode-help-parity-{:016x}",
                    getrandom::u64().unwrap()
                )),
        );
        fs::create_dir(&dir.0).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_greennode"))
            .arg("gen-docs")
            .arg(&dir.0)
            .env_clear()
            .env("HOME", &dir.0)
            .env("USERPROFILE", &dir.0)
            .output()
            .unwrap();
        assert!(output.status.success());
        dir
    }

    fn pages(&self) -> BTreeMap<String, String> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let name =
                    greennode_sdk::go_case::go_lower(path.file_stem().unwrap().to_str().unwrap());
                (name, fs::read_to_string(path).unwrap())
            })
            .collect()
    }
}

impl Drop for Wiki {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wiki_notes(page: &str, operation: Option<&str>) -> String {
    let notes = if let Some(operation) = operation {
        let (_, section) = page.split_once(&format!("\n## {operation}\n\n")).unwrap();
        let section = section
            .split_once("\n## ")
            .map_or(section, |(part, _)| part);
        let (kind, body) = section.split_once("\n\n").unwrap();
        assert!(kind.starts_with("Kind: "));
        let body = format!("\n\n{body}");
        let end = ["\n\n| Flag ", "\n\nNo fields.\n"]
            .into_iter()
            .filter_map(|marker| body.rfind(marker))
            .max()
            .unwrap();
        body[..end].trim().to_owned()
    } else {
        let (_, page) = page.split_once("\n# CLI: ").unwrap();
        let (_, body) = page.split_once("\n\n").unwrap();
        if body.starts_with("## ") {
            String::new()
        } else {
            body.split_once("\n## ").unwrap().0.trim().to_owned()
        }
    };
    notes.replace("\\<", "<")
}

#[test]
#[should_panic(expected = "unexpected Cobra description")]
fn rejects_changed_cobra_help_description() {
    normalize_help_flag(
        "greennode network create-nat-instance",
        &mut "help for network".to_owned(),
    );
}

#[test]
fn flag_help_uses_the_same_precedence_as_clap() {
    let flag = Arg::new("short")
        .long("short")
        .help("Short prose")
        .long_help("Long prose");
    assert_eq!(flag_description(&flag, false), "Short prose");
    assert_eq!(flag_description(&flag, true), "Long prose");
    assert_eq!(
        flag_description(&Arg::new("long").long_help("Long only"), false),
        "Long only"
    );
}

fn check_wiki_notes(
    registry: &Registry,
    wiki: &BTreeMap<String, String>,
    parts: &[&str],
    expected: Option<&str>,
) -> Result<(), String> {
    let registered = registry.services().iter().any(|service| match parts {
        [name] => service.name == *name,
        [name, op] => {
            service.name == *name
                && service
                    .operations
                    .iter()
                    .any(|operation| operation.name == *op)
        }
        _ => false,
    });
    match (registered, expected) {
        (true, Some(expected)) => {
            let key = format!("cli-{}", parts[0]);
            let page = wiki
                .get(&key)
                .ok_or_else(|| format!("missing generated page {key}"))?;
            let actual = wiki_notes(page, parts.get(1).copied());
            if actual == expected {
                Ok(())
            } else {
                Err(format!(
                    "wiki notes:\n  Go: {expected:?}\n  Rust: {actual:?}"
                ))
            }
        }
        (true, None) => Err("missing wiki_notes in baseline".into()),
        (false, Some(_)) => Err("unexpected wiki_notes for a built-in command".into()),
        (false, None) => Ok(()),
    }
}

#[test]
fn wiki_notes_are_required_for_services_and_operations_even_when_empty() {
    let registry = registered().unwrap();
    let wiki = BTreeMap::new();
    for path in [&["backup"][..], &["backup", "list-backends"]] {
        assert_eq!(
            check_wiki_notes(&registry, &wiki, path, None),
            Err("missing wiki_notes in baseline".into())
        );
    }
}

#[test]
fn shipped_command_help_matches_go() {
    let paths: Vec<String> =
        serde_json::from_str(include_str!("parity/shipped-commands.json")).unwrap();
    let mut baseline: BTreeMap<String, Help> =
        serde_json::from_str(include_str!("parity/help-v1.8.7.json")).unwrap();
    assert_eq!(paths, baseline.keys().cloned().collect::<Vec<_>>());
    apply_exceptions(
        &mut baseline,
        serde_json::from_str(include_str!("parity/help-exceptions.json")).unwrap(),
    );

    let registry = registered().unwrap();
    let mut root = command_with_registry(&registry);
    root.build();
    let mut differences = Vec::new();
    let wiki = Wiki::generate().pages();
    for path in paths {
        let parts = command_path(&path);
        let command = help_command(&root, &registry, &parts).unwrap();
        let summary = command
            .get_about()
            .map(ToString::to_string)
            .unwrap_or_default();
        let notes = command
            .get_long_about()
            .map(ToString::to_string)
            .unwrap_or_default();
        let long = command.get_long_about().is_some();
        let flags: BTreeMap<_, _> = command
            .get_arguments()
            .filter(|arg| {
                !arg.is_hide_set()
                    && (arg.is_next_line_help_set()
                        || if long {
                            !arg.is_hide_long_help_set()
                        } else {
                            !arg.is_hide_short_help_set()
                        })
            })
            .filter_map(|arg| Some((arg.get_long()?.to_owned(), flag_description(arg, long))))
            .collect();
        let expected = &baseline[&path];
        for (field, actual, expected) in [
            ("summary", summary.as_str(), expected.summary.as_str()),
            ("CLI long help", notes.as_str(), expected.cli_long.as_str()),
        ] {
            if actual != expected {
                differences.push(format!(
                    "{path} {field}:\n  Go: {expected:?}\n  Rust: {actual:?}"
                ));
            }
        }
        if let Err(error) =
            check_wiki_notes(&registry, &wiki, &parts, expected.wiki_notes.as_deref())
        {
            differences.push(format!("{path} {error}"));
        }
        let names: BTreeSet<_> = flags.keys().chain(expected.flags.keys()).collect();
        for name in names {
            if flags.get(name) != expected.flags.get(name) {
                differences.push(format!(
                    "{path} --{name}: Go {:?}, Rust {:?}",
                    expected.flags.get(name),
                    flags.get(name)
                ));
            }
        }
    }
    assert!(
        differences.is_empty(),
        "{} help differences:\n{}",
        differences.len(),
        differences.join("\n")
    );
}
