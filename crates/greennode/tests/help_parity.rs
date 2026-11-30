use std::collections::{BTreeMap, BTreeSet};

use greennode::{
    cli::{command_with_registry, help_command},
    services::registered,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Help {
    summary: String,
    flags: BTreeMap<String, String>,
    notes: String,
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
        help.summary = summary;
    }
    for exception in exceptions.notes {
        assert!(!exception.reason.trim().is_empty());
        assert!(!exception.commands.is_empty());
        assert_ne!(exception.baseline, exception.greennode);
        for path in exception.commands {
            let notes = &mut baseline.get_mut(&path).unwrap().notes;
            assert_eq!(
                notes.matches(&exception.baseline).count(),
                1,
                "stale or ambiguous note exception for {path}: {}",
                exception.reason
            );
            *notes = notes.replace(&exception.baseline, &exception.greennode);
        }
    }
    for help in baseline.values_mut() {
        help.summary = tool_names(&help.summary);
        help.notes = tool_names(&help.notes);
        for (flag, text) in &mut help.flags {
            if flag == "help" {
                assert!(text.starts_with("help for "));
                *text = "Print help".into();
            } else {
                *text = tool_names(text);
            }
        }
    }
    for link in exceptions.external_links {
        let from = format!("]({link})");
        let to = format!("](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/{link})");
        let mut used = false;
        for help in baseline
            .values_mut()
            .filter(|help| help.notes.contains(&from))
        {
            help.notes = help.notes.replace(&from, &to);
            used = true;
        }
        assert!(used, "stale external link exception for {link}");
    }
}

#[test]
fn shipped_command_help_matches_go() {
    let paths: Vec<String> =
        serde_json::from_str(include_str!("parity/shipped-commands.json")).unwrap();
    let mut baseline: BTreeMap<String, Help> =
        serde_json::from_str(include_str!("parity/help-v1.8.0.json")).unwrap();
    assert_eq!(paths, baseline.keys().cloned().collect::<Vec<_>>());
    apply_exceptions(
        &mut baseline,
        serde_json::from_str(include_str!("parity/help-exceptions.json")).unwrap(),
    );

    let registry = registered().unwrap();
    let mut root = command_with_registry(&registry);
    root.build();
    let mut differences = Vec::new();
    for path in paths {
        let parts: Vec<_> = path
            .split_ascii_whitespace()
            .skip(1)
            .take_while(|part| !part.starts_with('-'))
            .collect();
        let command = help_command(&root, &registry, &parts).unwrap();
        let summary = command
            .get_about()
            .map(ToString::to_string)
            .unwrap_or_default();
        let notes = command
            .get_long_about()
            .map(ToString::to_string)
            .unwrap_or_default();
        let prefix = format!("{summary}\n\n");
        let notes = notes.strip_prefix(&prefix).unwrap_or(&notes);
        let flags: BTreeMap<_, _> = command
            .get_arguments()
            .filter(|arg| !arg.is_hide_set())
            .filter_map(|arg| {
                Some((
                    arg.get_long()?.to_owned(),
                    arg.get_help().map(ToString::to_string).unwrap_or_default(),
                ))
            })
            .collect();
        let expected = &baseline[&path];
        for (field, actual, expected) in [
            ("summary", summary.as_str(), expected.summary.as_str()),
            ("notes", notes, expected.notes.as_str()),
        ] {
            if actual != expected {
                differences.push(format!(
                    "{path} {field}:\n  Go: {expected:?}\n  Rust: {actual:?}"
                ));
            }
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
