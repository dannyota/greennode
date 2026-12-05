use super::{ListDatabaseInstancesInput, wire::valid_id};
use crate::wire::product::{
    operation::Operation,
    redirect::{Classification, Retry},
    retry,
};
use http::{Method, StatusCode};

pub(super) struct ReadOperation {
    operation: Operation,
}

impl std::ops::Deref for ReadOperation {
    type Target = Operation;

    fn deref(&self) -> &Operation {
        &self.operation
    }
}

pub(super) fn read_operation(id: &'static str, template: &'static str) -> ReadOperation {
    ReadOperation {
        operation: Operation {
            id: id.strip_prefix("database.").unwrap_or(id),
            template,
            method: Method::GET,
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: &[StatusCode::OK],
            cap: 8 << 20,
            allow_recovery: true,
            allow_empty: false,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: true,
            reflection: crate::wire::product::operation::Reflection::Refuse,
            no_redirect: true,
            report_redirect: true,
            retry_config: retry::Config::default(),
        },
    }
}

pub(super) fn instance_page_query(input: &ListDatabaseInstancesInput) -> Option<(String, String)> {
    if input.page_number < 0 || input.page_size < 0 {
        return None;
    }
    let page = input.page_number.max(1).to_string();
    let size = if input.page_size == 0 {
        100
    } else {
        input.page_size
    }
    .to_string();
    Some((page, size))
}
pub(super) fn flavor_query<'a>(
    engine: &'a str,
    version: &'a str,
    zone: &'a str,
) -> Option<[(&'static str, &'a str); 3]> {
    (valid_id(engine) && !version.is_empty() && valid_id(zone)).then_some([
        ("type", engine),
        ("version", version),
        ("zoneId", zone),
    ])
}
