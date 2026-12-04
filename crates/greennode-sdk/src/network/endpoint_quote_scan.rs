use std::{collections::HashSet, time::Duration};

use serde::Serialize;
use serde_json::{Map, Value, value::RawValue};

use crate::model::wire::{Field, go_json};
use crate::wire::product::{
    guard::{ReceiptClass, SourceSet},
    options::{Options, PathIds},
    output::{FieldScan, PublicOutput},
};
use crate::{Error, ErrorClass};

use super::endpoint_filters::Filter;
use super::endpoint_quote::fields;
use super::endpoint_quote_scope::{EndpointQuote, endpoint_envelope};
use super::inventory::{Selection, bind_response};
use super::wire::{Fields, Read};

#[derive(Serialize)]
#[serde(transparent)]
struct ScanPage {
    #[serde(skip)]
    rows: Vec<Box<RawValue>>,
    operands: Vec<Value>,
}

crate::error::debug_record!(ScanPage unit);

impl PublicOutput for ScanPage {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.operands.public_reflects(scan, identifier)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Page {
    size: i64,
    total: i64,
    pages: i64,
}

pub(super) struct Scan<'a> {
    pub(super) read: Read,
    pub(super) suffix: &'a [&'a str],
    pub(super) filters: &'a [Filter<'a>],
    pub(super) query: &'a [(&'a str, &'a str)],
    pub(super) required: &'a [&'a str],
    pub(super) require_paging: bool,
    pub(super) delete_projection: bool,
}

impl<'a> Scan<'a> {
    pub(super) fn new(read: Read, required: &'a [&'a str]) -> Self {
        Self {
            read,
            suffix: &[],
            filters: &[],
            query: &[],
            required,
            require_paging: false,
            delete_projection: false,
        }
    }
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl EndpointQuote<'_> {
    pub(super) async fn scan(
        &mut self,
        spec: Scan<'_>,
    ) -> Result<(Vec<Box<RawValue>>, SourceSet), Error> {
        let read = Read {
            id: self.operation,
            ..spec.read
        };
        let ctx = self.ctx.child_with_deadline(
            self.client.session.clock().monotonic_now() + Duration::from_secs(30),
        );
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        let mut previous = None;
        let mut retained = 0_usize;
        let mut pages = SourceSet::default();
        let path: Vec<_> = [self.zone.as_str(), self.project.as_str()]
            .into_iter()
            .chain(spec.suffix.iter().copied())
            .collect();
        let filters = serde_json::to_string(spec.filters)
            .map_err(|_| Error::new(ErrorClass::InvalidInput))?;
        let identifiers = Filter::identifiers(spec.filters);
        for page in 1..=50 {
            let params = format!(r#"{{"search":{filters},"sort":{{}},"page":{page},"size":1000}}"#);
            let query: Vec<_> = [("params", params.as_str())]
                .into_iter()
                .chain(spec.query.iter().copied())
                .collect();
            let mut sources = self.sources.clone();
            sources.extend(&pages);
            let reply = self
                .client
                .read_response(
                    &ctx,
                    &self.base,
                    read,
                    Selection {
                        path: &path,
                        query: &query,
                        options: Options {
                            identifier_values: &identifiers,
                            receipt_class: ReceiptClass::Page,
                            ..Options::with_sources(&sources)
                        },
                    },
                    self.evidence,
                )
                .await?;
            let (decoded, source) =
                bind_response(&reply, read.id, ReceiptClass::Page, self.evidence, |body| {
                    let invalid = || read.invalid(self.evidence);
                    retained = retained.saturating_add(body.len());
                    if retained > 4 << 20 {
                        return Err(invalid());
                    }
                    let text = go_json(body);
                    let envelope =
                        endpoint_envelope(&text, self.evidence).map_err(|()| invalid())?;
                    if !envelope.only(&[
                        "message",
                        "code",
                        "success",
                        "data",
                        "page",
                        "size",
                        "total",
                        "totalPage",
                    ]) {
                        return Err(invalid());
                    }
                    let info =
                        page_info(&envelope, page, spec.require_paging).map_err(|()| invalid())?;
                    if page > 1 && previous != info {
                        return Err(invalid());
                    }
                    previous = info;
                    let data: Vec<&RawValue> = match envelope.raw("data").map_err(|()| invalid())? {
                        Some(raw) => serde_json::from_str(raw.get()).map_err(|_| invalid())?,
                        None if info.is_some_and(|info| info.total == 0) => Vec::new(),
                        None => return Err(invalid()),
                    };
                    let count = i64::try_from(data.len()).map_err(|_| invalid())?;
                    if info.is_some_and(|info| {
                        let expected = if info.total == 0 {
                            0
                        } else if page == info.pages {
                            info.total - info.size * (info.pages - 1)
                        } else {
                            info.size
                        };
                        count != expected
                    }) {
                        return Err(invalid());
                    }
                    let mut operands = Vec::with_capacity(data.len());
                    for raw in &data {
                        let row = fields(raw).map_err(|()| invalid())?;
                        for key in spec.required {
                            let valid = match *key {
                                "isEnabled" | "isDefault" => row.required::<bool>(key).is_ok(),
                                "zone" => row
                                    .required::<Fields<'_>>(key)
                                    .and_then(|zone| zone.required::<String>("uuid"))
                                    .is_ok(),
                                _ => row.required::<String>(key).is_ok(),
                            };
                            if !valid {
                                return Err(invalid());
                            }
                        }
                        let id: String = row.required("uuid").map_err(|()| invalid())?;
                        if !PathIds::Strict.allows(&id)
                            || self.evidence.id_reflects(&id)
                            || !seen.insert(id)
                        {
                            return Err(invalid());
                        }
                        operands.push(
                            project_row(&row, spec.required, spec.delete_projection)
                                .map_err(|()| invalid())?,
                        );
                        retained = retained.saturating_add(128);
                        if retained > 4 << 20 {
                            return Err(invalid());
                        }
                    }
                    Ok(ScanPage {
                        rows: data.into_iter().map(ToOwned::to_owned).collect(),
                        operands,
                    })
                })?;
            pages.extend(&source);
            rows.extend(decoded.rows);
            if previous.is_none_or(|info| page >= info.pages) {
                return Ok((rows, pages));
            }
        }
        Err(read.invalid(self.evidence))
    }
}

fn project_row(row: &Fields<'_>, required: &[&str], delete: bool) -> Result<Value, ()> {
    let fields = if required.is_empty() && delete {
        &["uuid", "vpcId", "status", "endpointType", "enableDnsName"][..]
    } else if required.is_empty() {
        &[
            "uuid",
            "vpcId",
            "status",
            "endpointType",
            "enableDnsName",
            "endpointName",
            "zoneUuid",
            "endpointServiceId",
        ][..]
    } else {
        required
    };
    let mut result = Map::new();
    for &field in fields {
        if let Some(value) = row.raw(field)? {
            let value = if field == "zone" {
                let zone: Fields<'_> = serde_json::from_str(value.get()).map_err(|_| ())?;
                serde_json::json!({"uuid": zone.required::<String>("uuid")?})
            } else {
                serde_json::from_str(value.get()).map_err(|_| ())?
            };
            result.insert(field.into(), value);
        }
    }
    if required.is_empty() {
        for (parent, children) in [
            ("project", &["VServerProjectId"][..]),
            ("subnet", &["uuid"][..]),
            ("packageId", &["uuid"][..]),
            ("service", &["uuid", "name"][..]),
        ] {
            if delete && matches!(parent, "subnet" | "packageId") {
                continue;
            }
            if let Ok(Some(nested)) = row.optional::<Fields<'_>>(parent) {
                let children = if delete && parent == "service" {
                    &["uuid"][..]
                } else {
                    children
                };
                result.insert(parent.into(), project_row(&nested, children, false)?);
            }
        }
    }
    Ok(Value::Object(result))
}

fn page_info(envelope: &Fields<'_>, page: i64, require: bool) -> Result<Option<Page>, ()> {
    if !envelope.has_any(&["page", "size", "total", "totalPage"]) {
        return if require || page != 1 {
            Err(())
        } else {
            Ok(None)
        };
    }
    let value = |name| envelope.required::<Field<Option<i64>>>(name)?.0.ok_or(());
    let size = value("size")?;
    let total = value("total")?;
    let pages = value("totalPage")?;
    if value("page")? != page
        || size <= 0
        || total < 0
        || !(0..=50).contains(&pages)
        || total / size + i64::from(total % size != 0) != pages
        || (page > pages && total != 0)
    {
        return Err(());
    }
    Ok(Some(Page { size, total, pages }))
}
