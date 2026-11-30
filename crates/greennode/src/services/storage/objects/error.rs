use greennode_sdk::{
    ContextEnd, Error, ErrorClass, Failure,
    storage::{ObjectOutputWithheld, ObjectUnconfirmed},
};

use crate::cli::{dispatch::LocalError, object_files::FileFailure};

use super::Action;

pub(super) fn withheld_error(action: Action) -> LocalError {
    if action == Action::Get {
        return LocalError {
            code: "OutputWithheld",
            message: "download metadata withheld before file publication".into(),
            exit: 1,
        };
    }
    crate::cli::mark_operation_completed();
    LocalError {
        code: "OutputWithheld",
        ..completion_diagnostic(action, false)
    }
}

pub(super) fn completed_error(action: Action, query: bool) -> CommandError {
    completion_diagnostic(action, query).into()
}

fn completion_diagnostic(action: Action, query: bool) -> LocalError {
    let repeat = if action.transfer() {
        "transfer"
    } else {
        "operation"
    };
    let suffix = if query { ": metadata query failed" } else { "" };
    LocalError {
        code: if query {
            "QueryFailed"
        } else {
            "RequestFailed"
        },
        message: format!(
            "{} completed; metadata output failed; do not retry the {repeat}{suffix}",
            action.completed()
        )
        .into(),
        exit: 1,
    }
}

pub(super) fn failed(message: &'static str) -> LocalError {
    LocalError {
        code: "RequestFailed",
        message: message.into(),
        exit: 1,
    }
}

pub(super) enum CommandError {
    Local(LocalError),
    Context(LocalError, ContextEnd),
    Sdk(Box<Error>),
}

impl CommandError {
    pub(super) fn file(message: &'static str, error: FileFailure) -> Self {
        match error {
            FileFailure::Io => failed(message).into(),
            FileFailure::Published(message) => {
                crate::cli::mark_operation_completed();
                failed(message).into()
            }
            FileFailure::Context(end) => {
                let cause = match end {
                    ContextEnd::Cancelled => "context canceled",
                    ContextEnd::DeadlineExceeded => "context deadline exceeded",
                };
                let error = LocalError {
                    message: format!("{message}: {cause}").into(),
                    ..failed(message)
                };
                Self::Context(error, end)
            }
        }
    }
    pub(super) fn sdk(error: Error) -> Self {
        Self::Sdk(Box::new(error))
    }
    pub(super) fn status(&self) -> Option<u16> {
        if let Self::Sdk(error) = self {
            error.api_error().and_then(|api| api.status())
        } else {
            None
        }
    }
    pub(super) fn debug_code(&self) -> &'static str {
        if let Self::Context(_, end) = self {
            return match end {
                ContextEnd::Cancelled => "Canceled",
                ContextEnd::DeadlineExceeded => "DeadlineExceeded",
            };
        }
        if let Self::Sdk(error) = self {
            if error.detail::<ObjectOutputWithheld>().is_some() {
                return "OutputWithheld";
            }
            match error.detail::<ObjectUnconfirmed>() {
                Some(ObjectUnconfirmed::Copy) => return "ObjectCopyUnconfirmed",
                Some(ObjectUnconfirmed::Delete) => return "ObjectDeleteUnconfirmed",
                Some(ObjectUnconfirmed::Put) => return "ObjectWriteUnconfirmed",
                _ => {}
            }
            if error.has_identity(ErrorClass::Cancelled) {
                return "Canceled";
            }
            if error.has_identity(ErrorClass::DeadlineExceeded) {
                return "DeadlineExceeded";
            }
        }
        "RequestFailed"
    }
}

impl From<LocalError> for CommandError {
    fn from(error: LocalError) -> Self {
        Self::Local(error)
    }
}
impl<T> From<Failure<T>> for CommandError {
    fn from(failure: Failure<T>) -> Self {
        Self::sdk(failure.into_parts().0)
    }
}
