use http::{Method, StatusCode};
use serde_json::value::RawValue;

use crate::endpoint::Base;
use crate::error::SafeText;
use crate::model::wire::{Field, WireField, go_json};
use crate::wire::product::{
    evidence::Evidence,
    guard::{ReceiptClass, SourceSet},
    operation::{self, Operation, RouteAuth},
    options::{Options, PathIds},
    output::PublicOutput,
    redirect::{Classification, Retry},
    retry,
    sender::Response,
};
use crate::wire::strict_json;
use crate::{ApiError, Error, ErrorClass, PagedList, RequestContext, model};

use super::Client;
use super::inventory::{Selection, bind_response, source_options};
use super::wire::Fields;

#[cfg(test)]
mod tests;

pub(super) const CAP: usize = 8 << 20;
const ROUTE_TABLE_WITHHELD: &str = "security group response withheld";
const VPN_WITHHELD: &str = "VPN request failed; server details withheld";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ResponseKind {
    Standard,
    RouteTable,
    Vpn,
}

#[derive(Clone, Copy)]
pub(super) struct InventoryRead {
    pub(in crate::network) id: &'static str,
    template: &'static str,
    kind: ResponseKind,
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl InventoryRead {
    pub(super) const fn new(id: &'static str, template: &'static str, kind: ResponseKind) -> Self {
        Self { id, template, kind }
    }

    pub(super) const fn standard(id: &'static str, template: &'static str) -> Self {
        Self::new(id, template, ResponseKind::Standard)
    }

    pub(super) fn input_error(self, reason: &str, evidence: &Evidence) -> Error {
        self.validation_error(ErrorClass::InvalidInput, "InvalidUsage", reason, evidence)
    }

    pub(super) fn config_error(self, reason: &str, evidence: &Evidence) -> Error {
        self.validation_error(ErrorClass::InvalidConfig, "InvalidConfig", reason, evidence)
    }

    fn validation_error(
        self,
        class: ErrorClass,
        code: &str,
        reason: &str,
        evidence: &Evidence,
    ) -> Error {
        let message = match class {
            ErrorClass::InvalidConfig => "vngcloud: invalid config",
            _ => "vngcloud: invalid input",
        };
        let api = ApiError::without_fallback(
            "",
            None,
            SafeText::new(code, &[]),
            SafeText::new(&format!("{message}: {} {reason}", self.id), &[]),
            false,
        );
        Error::new(class).with_cause(evidence.screen_error(Error::from_api(api)))
    }

    pub(super) fn check_id(
        self,
        field: &str,
        id: &str,
        charset: PathIds,
        evidence: &Evidence,
    ) -> Result<(), Error> {
        if evidence.id_reflects(id) {
            return Err(Error::new(ErrorClass::InvalidInput));
        }
        if id.is_empty() {
            return Err(self.input_error(&format!("requires {field}"), evidence));
        }
        if !charset.allows(id) {
            let pattern = match charset {
                PathIds::Strict => "^[A-Za-z0-9-]+$",
                PathIds::WithUnderscore => "^[A-Za-z0-9_-]+$",
            };
            return Err(self.input_error(&format!("requires {field} to match {pattern}"), evidence));
        }
        Ok(())
    }

    pub(super) fn invalid(self, evidence: &Evidence) -> Error {
        match self.kind {
            ResponseKind::Vpn => self.api(
                Some(StatusCode::OK),
                "InvalidResponse",
                "invalid VPN response; body withheld",
                false,
                evidence,
            ),
            ResponseKind::RouteTable => self.api(
                None,
                "InvalidResponse",
                "invalid floating IP response; body withheld",
                false,
                evidence,
            ),
            ResponseKind::Standard => self.api(
                None,
                "",
                &format!("{}: request failed: response failed to decode", self.id),
                false,
                evidence,
            ),
        }
    }

    pub(super) fn incomplete(self, evidence: &Evidence) -> Error {
        self.api(
            None,
            "InvalidResponse",
            "invalid or incomplete inventory; body withheld",
            false,
            evidence,
        )
    }

    fn malformed(self, evidence: &Evidence) -> Error {
        if self.kind == ResponseKind::RouteTable {
            self.api(
                None,
                "",
                "response failed to decode; body withheld",
                false,
                evidence,
            )
        } else {
            self.invalid(evidence)
        }
    }

    pub(super) fn vpn_refused(
        self,
        status: Option<StatusCode>,
        retryable: bool,
        evidence: &Evidence,
    ) -> Error {
        self.api(status, "", VPN_WITHHELD, retryable, evidence)
    }

    fn api_copying(
        self,
        status: Option<StatusCode>,
        source: &ApiError,
        message: &str,
        retryable: bool,
        evidence: &Evidence,
    ) -> Error {
        evidence.screen_error(Error::from_api(ApiError::new_copying(
            source,
            self.id,
            status.map(|status| status.as_u16()),
            SafeText::new(message, &[]),
            retryable,
        )))
    }

    fn api(
        self,
        status: Option<StatusCode>,
        code: &str,
        message: &str,
        retryable: bool,
        evidence: &Evidence,
    ) -> Error {
        evidence.screen_error(Error::from_api(ApiError::new(
            self.id,
            status.map(|status| status.as_u16()),
            SafeText::new(code, &[]),
            SafeText::new(message, &[]),
            retryable,
        )))
    }

    pub(super) fn fields<'a>(
        self,
        text: &'a str,
        evidence: &Evidence,
    ) -> Result<Fields<'a>, Error> {
        let parse_error = || {
            if self.kind == ResponseKind::RouteTable {
                self.incomplete(evidence)
            } else {
                self.invalid(evidence)
            }
        };
        let text = match (self.kind, text) {
            (ResponseKind::Standard, "") => "{}",
            (ResponseKind::RouteTable, "") => return Err(self.invalid(evidence)),
            _ => text,
        };
        let raw: &RawValue = serde_json::from_str(text).map_err(|_| self.malformed(evidence))?;
        if raw.get() == "null" && self.kind == ResponseKind::Standard {
            return serde_json::from_str("{}").map_err(|_| parse_error());
        }
        strict_json::validate(text.as_bytes(), &[], text.len())
            .map_err(|_| self.invalid(evidence))?;
        serde_json::from_str(text).map_err(|_| parse_error())
    }
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl Client {
    pub(super) fn vserver_inventory_base(&self) -> Result<&Base, Error> {
        self.session
            .endpoints()
            .vserver
            .as_ref()
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))
    }

    pub(super) async fn inventory_project(
        &self,
        ctx: &RequestContext,
        inputs: &[&str],
        evidence: &mut Evidence,
    ) -> Result<String, Error> {
        self.inventory_project_with_binding(ctx, inputs, evidence, None)
            .await
    }

    pub(super) async fn inventory_project_with_binding(
        &self,
        ctx: &RequestContext,
        inputs: &[&str],
        evidence: &mut Evidence,
        project: Option<&str>,
    ) -> Result<String, Error> {
        if inputs.iter().any(|value| evidence.text_reflects(value)) {
            return Err(Error::new(ErrorClass::InvalidInput));
        }
        let project = match project {
            Some(project) => project.to_owned(),
            None => self
                .session
                .require_project_id_with_evidence(ctx, evidence)
                .await
                .map_err(|error| *error)?,
        };
        if evidence.id_reflects(&project) {
            return Err(Error::new(ErrorClass::InvalidInput));
        }
        Ok(project)
    }

    pub(super) async fn read_route_inventory<T: serde::Serialize>(
        &self,
        ctx: &RequestContext,
        base: &Base,
        read: InventoryRead,
        (path, query): (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        decode: impl FnOnce(&[u8], &Evidence) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let reply = self
            .route_inventory_response(
                ctx,
                base,
                read,
                Selection {
                    path,
                    query,
                    options: source_options(&SourceSet::default()),
                },
                evidence,
            )
            .await?;
        super::wire_fields::decode_accepted(&reply, evidence, decode)
    }

    pub(super) async fn route_inventory_response(
        &self,
        ctx: &RequestContext,
        base: &Base,
        read: InventoryRead,
        selection: Selection<'_>,
        evidence: &mut Evidence,
    ) -> Result<Response, Error> {
        self.route_inventory_response_with_gate(ctx, base, read, selection, evidence, None)
            .await
    }

    pub(super) async fn route_inventory_response_with_gate(
        &self,
        ctx: &RequestContext,
        base: &Base,
        read: InventoryRead,
        selection: Selection<'_>,
        evidence: &mut Evidence,
        gate: Option<&dyn crate::wire::product::decision::Gate>,
    ) -> Result<Response, Error> {
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime_with_gate(ctx, &mut jitter, gate)
            .map_err(|error| *error)?;
        let operation = Operation {
            id: read.id,
            template: read.template,
            method: Method::GET,
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: &[StatusCode::OK],
            cap: CAP,
            allow_recovery: true,
            allow_empty: false,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: read.kind != ResponseKind::Standard,
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: read.kind == ResponseKind::RouteTable,
            report_redirect: read.kind == ResponseKind::RouteTable,
            retry_config: retry::Config::default(),
        };
        let options = Options {
            path_ids: if read.kind != ResponseKind::Vpn {
                PathIds::WithUnderscore
            } else {
                PathIds::Strict
            },
            ..selection.options
        };
        let response = operation::execute_raw(
            runtime,
            base,
            &operation,
            &options,
            selection.path,
            selection.query,
            RouteAuth::Bearer(self.session.bearer_source()),
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .map_err(|failure| {
            let error = failure.into_parts().0;
            if matches!(
                error.class(),
                ErrorClass::Cancelled | ErrorClass::DeadlineExceeded
            ) {
                return evidence.screen_error(error);
            }
            if error.is_body_too_large() {
                if read.kind != ResponseKind::Standard {
                    return read.invalid(evidence).with_body_too_large();
                }
            } else if read.kind != ResponseKind::Standard
                && let Some(api) = error.api_error()
                && api.is_for_operation(read.id)
            {
                let status = api
                    .observed_status()
                    .and_then(|status| StatusCode::from_u16(status).ok());
                if read.kind == ResponseKind::Vpn {
                    if status == Some(StatusCode::OK) {
                        return read.invalid(evidence);
                    }
                    return read
                        .vpn_refused(status, api.retryable(), evidence)
                        .retaining_response_mapping(error);
                }
                if status.is_some() {
                    return read
                        .api_copying(status, api, ROUTE_TABLE_WITHHELD, api.retryable(), evidence)
                        .retaining_response_mapping(error);
                }
            }
            evidence.screen_error(error)
        })?;
        if response.status == StatusCode::OK {
            return Ok(response);
        }
        let status = response.status;
        response
            .classify(
                read.id,
                operation.success,
                (true, false, operation.retry),
                false,
            )
            .map(|()| response)
            .map_err(|error| {
                if read.kind == ResponseKind::Vpn {
                    let retryable = matches!(status.as_u16(), 429 | 502..=504);
                    return read
                        .vpn_refused(Some(status), retryable, evidence)
                        .retaining_response_mapping(*error);
                }
                if read.kind == ResponseKind::RouteTable
                    && let Some(api) = error.api_error()
                {
                    return read
                        .api_copying(
                            Some(status),
                            api,
                            ROUTE_TABLE_WITHHELD,
                            api.retryable(),
                            evidence,
                        )
                        .retaining_response_mapping(*error);
                }
                evidence.screen_error(*error)
            })
    }

    pub(super) async fn inventory_page<T: WireField + serde::Serialize>(
        &self,
        ctx: &RequestContext,
        read: InventoryRead,
        project: &str,
        input: (&str, i64, i64),
        evidence: &mut Evidence,
    ) -> Result<(PagedList<T>, usize), Error> {
        let (name, page, size) = page_query(input);
        let query = [("name", name), ("page", &page), ("size", &size)];
        let base = self.vserver_inventory_base()?;
        let mut bytes = 0;
        let page = self
            .read_route_inventory(
                ctx,
                base,
                read,
                (&[project], &query),
                evidence,
                |raw, evidence| {
                    bytes = raw.len();
                    parse_inventory_page(read, raw, evidence)
                },
            )
            .await?;
        Ok((page, bytes))
    }

    pub(super) async fn inventory_guarded_page<T: WireField + serde::Serialize + PublicOutput>(
        &self,
        ctx: &RequestContext,
        read: InventoryRead,
        project: &str,
        evidence: &mut Evidence,
    ) -> Result<(PagedList<T>, usize, SourceSet), Error> {
        let (name, page, size) = page_query(("", 0, 0));
        let query = [("name", name), ("page", &page), ("size", &size)];
        let sources = SourceSet::default();
        let scope = evidence.guard_reads();
        let response = self
            .route_inventory_response(
                ctx,
                self.vserver_inventory_base()?,
                read,
                Selection {
                    path: &[project],
                    query: &query,
                    options: Options {
                        receipt_class: ReceiptClass::Page,
                        ..Options::with_sources(&sources)
                    },
                },
                evidence,
            )
            .await?;
        drop(scope);
        let mut bytes = 0;
        let (page_data, proof) =
            bind_response(&response, read.id, ReceiptClass::Page, evidence, |body| {
                bytes = body.len();
                crate::model::wire::decode_guarded(|| parse_inventory_page(read, body, evidence))
            })?;
        Ok((page_data, bytes, proof))
    }

    pub(super) async fn list_route_inventory<T: WireField + serde::Serialize>(
        &self,
        ctx: &RequestContext,
        read: InventoryRead,
        input: (&str, i64, i64),
    ) -> Result<PagedList<T>, Error> {
        let mut evidence = self.request_evidence(ctx)?;
        let project = self
            .inventory_project(ctx, &[input.0], &mut evidence)
            .await?;
        let (mut output, _) = self
            .inventory_page(ctx, read, &project, input, &mut evidence)
            .await?;
        redact_page(read, &mut output, &evidence)?;
        Ok(output)
    }
}

fn page_query((name, page, size): (&str, i64, i64)) -> (&str, String, String) {
    let page = if page > 0 { page } else { model::DEFAULT_PAGE }.to_string();
    let size = if size > 0 {
        size
    } else {
        model::DEFAULT_PAGE_SIZE
    }
    .to_string();
    (name, page, size)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn parse_inventory_page<T: WireField>(
    read: InventoryRead,
    raw: &[u8],
    evidence: &Evidence,
) -> Result<PagedList<T>, Error> {
    let text = go_json(raw);
    let fields = read.fields(&text, evidence)?;
    let output = (|| {
        let items = if read.id == "network.ListVirtualIPAddresses"
            && !crate::model::wire::guarded_decoding()
        {
            crate::model::wire::decode_lenient(|| field(&fields, "listData"))?
        } else {
            field(&fields, "listData")?
        };
        Ok(PagedList {
            items,
            page: field(&fields, "page")?,
            page_size: field(&fields, "pageSize")?,
            total_page: field(&fields, "totalPage")?,
            total_item: field(&fields, "totalItem")?,
        })
    })();
    output.map_err(|()| read.invalid(evidence))
}

pub(super) fn field<T: WireField>(fields: &Fields<'_>, name: &str) -> Result<T, ()> {
    let raw = if crate::model::wire::guarded_decoding() {
        fields.raw(name)?
    } else {
        fields.output_raw(name)?
    };
    raw.map(|raw| serde_json::from_str::<Field<T>>(raw.get()).map_err(|_| ()))
        .transpose()
        .map(|field| field.map_or_else(T::default, |field| field.0))
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(super) fn redact_page<T: WireField + serde::Serialize>(
    read: InventoryRead,
    output: &mut PagedList<T>,
    evidence: &Evidence,
) -> Result<(), Error> {
    let numbers = [
        output.page,
        output.page_size,
        output.total_page,
        output.total_item,
    ];
    if numbers
        .into_iter()
        .any(|mut value| evidence.text_reflects(&value.to_string()) || !value.redact(evidence))
        || ids_reflect(&output.items, evidence)
        || !output.items.redact(evidence)
    {
        return Err(read.invalid(evidence));
    }
    Ok(())
}

pub(super) fn ids_reflect<T: serde::Serialize>(value: &T, evidence: &Evidence) -> bool {
    serde_json::to_value(value).map_or(true, |value| evidence.output_fields_reflect(&value))
}

macro_rules! paged_input {
    ($(#[$meta:meta])* $input:ident) => {
        $(#[$meta])*
        #[derive(Clone, Default)]
        pub struct $input {
            /// Optional display-name filter.
            pub name: String,
            /// Page number. Nonpositive values use the default.
            pub page: i64,
            /// Page size. Nonpositive values use the default.
            pub size: i64,
        }

        crate::error::debug_record!($input { name, page, size });
    };
}

macro_rules! required_id_input {
    ($(#[$meta:meta])* $input:ident, $id:ident) => {
        $(#[$meta])*
        #[derive(Clone)]
        pub struct $input {
            /// Identifies the resource in the selected project.
            pub $id: String,
        }

        crate::error::debug_record!($input { $id });

        impl $input {
            /// Selects the resource by identifier.
            pub fn new(id: impl Into<String>) -> Self {
                Self { $id: id.into() }
            }
        }
    };
}

pub(super) use {paged_input, required_id_input};
