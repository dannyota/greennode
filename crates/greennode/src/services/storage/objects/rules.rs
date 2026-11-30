use greennode_sdk::storage::{ObjectExists, ObjectUnconfirmed};

use crate::cli::errors::{Rule, RuleExit, RuleName, RuleOperation};

pub(in crate::services::storage) const RULES: &[Rule] = &[
    Rule {
        identity: "object-copy-unconfirmed",
        matches: |e| e.detail::<ObjectUnconfirmed>() == Some(&ObjectUnconfirmed::Copy),
        name: Some(RuleName {
            rank: 5,
            code: "ObjectCopyUnconfirmed",
            operation: RuleOperation::Fixed("storage.CopyObject"),
            include_api_status: true,
        }),
        exit: Some(RuleExit::Failure),
        message: Some(
            "storage: object copy is unconfirmed; inspect the destination before deciding whether to repeat the copy",
        ),
    },
    Rule {
        identity: "object-delete-unconfirmed",
        matches: |e| e.detail::<ObjectUnconfirmed>() == Some(&ObjectUnconfirmed::Delete),
        name: Some(RuleName {
            rank: 6,
            code: "ObjectDeleteUnconfirmed",
            operation: RuleOperation::Fixed("storage.DeleteObject"),
            include_api_status: true,
        }),
        exit: Some(RuleExit::Failure),
        message: Some(
            "storage: object delete is unconfirmed; inspect the current key and version history before deciding whether to delete again",
        ),
    },
    Rule {
        identity: "object-write-unconfirmed",
        matches: |e| e.detail::<ObjectUnconfirmed>() == Some(&ObjectUnconfirmed::Put),
        name: Some(RuleName {
            rank: 7,
            code: "ObjectWriteUnconfirmed",
            operation: RuleOperation::Api,
            include_api_status: true,
        }),
        exit: Some(RuleExit::Failure),
        message: None,
    },
    Rule {
        identity: "object-exists",
        matches: |e| e.detail::<ObjectExists>().is_some(),
        name: None,
        exit: Some(RuleExit::Failure),
        message: None,
    },
];
