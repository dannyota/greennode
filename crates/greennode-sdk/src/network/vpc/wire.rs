use std::collections::{BTreeMap, HashSet};

use serde_json::value::RawValue;

use crate::error::SafeText;
use crate::model::wire::{Field, WireField, decode_guarded, guarded_decoding};
use crate::wire::product::{
    evidence::Evidence,
    guard::{ReceiptClass, SourceSet},
    options::{AttemptCheck, Options, PathIds},
    output::PublicOutput,
};
use crate::wire::strict_json::field_matches;
use crate::{
    ApiError, DEFAULT_PAGE, DEFAULT_PAGE_SIZE, Error, ErrorClass, PagedList, RequestContext,
};

use super::super::{
    Client,
    inventory::{bind_response, source_options},
};

mod raw;
pub(super) use raw::{FallbackTarget, RawRead, fallback_sources, text as read_text};

const CAP: usize = 8 << 20;
const MAX_PAGES: i64 = 50;
const MAX_ROWS: i64 = 500_000;
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(test)]
thread_local! {
    pub(super) static READ_DEADLINE: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
    pub(super) static WALK_DEADLINE: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

pub(super) fn read_deadline() -> std::time::Duration {
    #[cfg(test)]
    if let Some(deadline) = READ_DEADLINE.with(std::cell::Cell::get) {
        return deadline;
    }
    DEADLINE
}

pub(super) fn walk_deadline() -> std::time::Duration {
    #[cfg(test)]
    if let Some(deadline) = WALK_DEADLINE.with(std::cell::Cell::get) {
        return deadline;
    }
    DEADLINE
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Style {
    Plain,
    Protected,
    Inventory,
}

#[derive(Clone, Copy)]
pub(super) struct Read {
    pub(in crate::network) id: &'static str,
    template: &'static str,
    style: Style,
    fallback_server_error: bool,
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl Read {
    pub(super) const fn new(id: &'static str, template: &'static str, style: Style) -> Self {
        Self {
            id,
            template,
            style,
            fallback_server_error: false,
        }
    }

    pub(super) const fn with_fallback(mut self) -> Self {
        self.fallback_server_error = true;
        self
    }

    pub(super) const fn with_operation(mut self, id: &'static str) -> Self {
        self.id = id;
        self
    }

    pub(super) fn path(self, field: &str, id: &str) -> Result<(), Error> {
        if PathIds::Strict.allows(id) {
            return Ok(());
        }
        let requirement = if id.is_empty() {
            ""
        } else {
            " to match ^[A-Za-z0-9-]+$"
        };
        let message = format!(
            "vngcloud: invalid input: {} requires {field}{requirement}",
            self.id
        );
        Err(
            Error::new(ErrorClass::InvalidInput).with_cause(Error::from_api(
                ApiError::without_fallback(
                    "",
                    None,
                    SafeText::new("InvalidUsage", &[]),
                    SafeText::new(&message, &[]),
                    false,
                ),
            )),
        )
    }

    fn api(self, status: Option<u16>, code: &str, message: &str, retryable: bool) -> Error {
        Error::from_api(ApiError::without_fallback(
            self.id,
            status,
            SafeText::new(code, &[]),
            SafeText::new(message, &[]),
            retryable,
        ))
    }

    fn api_copying(
        self,
        status: Option<u16>,
        source: &ApiError,
        message: &str,
        retryable: bool,
    ) -> Error {
        Error::from_api(ApiError::new_copying(
            source,
            self.id,
            status,
            SafeText::new(message, &[]),
            retryable,
        ))
    }

    fn syntax(self) -> Error {
        if self.style == Style::Plain {
            let message = format!("{}: request failed: response failed to decode", self.id);
            self.api(None, "", &message, false)
        } else {
            self.api(None, "", "response failed to decode; body withheld", false)
        }
    }

    fn protected_invalid(self) -> Error {
        self.api(
            None,
            "InvalidResponse",
            "invalid floating IP response; body withheld",
            false,
        )
    }

    pub(super) fn invalid(self) -> Error {
        match self.style {
            Style::Plain => self.syntax(),
            Style::Protected => self.protected_invalid(),
            Style::Inventory => self.api(
                None,
                "InvalidResponse",
                "invalid or incomplete inventory; body withheld",
                false,
            ),
        }
    }
}

pub(super) struct Walk<T> {
    pub(super) read: Read,
    pub(super) invalid_read: Read,
    pub(super) path_ids: PathIds,
    pub(super) identity: fn(&T) -> &str,
    pub(super) validate: fn(&str) -> Result<(), ()>,
}

pub(super) struct Reads<'a> {
    client: &'a Client,
    ctx: &'a RequestContext,
    evidence: Evidence,
    project: Option<String>,
    gate: Option<std::sync::Arc<crate::wire::product::target_lock::TargetLock>>,
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl<'a> Reads<'a> {
    pub(super) fn new(client: &'a Client, ctx: &'a RequestContext) -> Result<Self, Error> {
        Ok(Self {
            client,
            ctx,
            evidence: client.request_evidence(ctx)?,
            project: None,
            gate: None,
        })
    }

    pub(super) fn with_evidence(
        client: &'a Client,
        ctx: &'a RequestContext,
        evidence: Evidence,
    ) -> Self {
        Self {
            client,
            ctx,
            evidence,
            project: None,
            gate: None,
        }
    }

    pub(super) fn bind_project(
        &mut self,
        project: &str,
        gate: std::sync::Arc<crate::wire::product::target_lock::TargetLock>,
    ) {
        self.project = Some(project.to_owned());
        self.gate = Some(gate);
    }

    pub(super) fn into_evidence(self) -> Evidence {
        self.evidence
    }

    pub(super) fn screen(&self, error: Error) -> Error {
        self.evidence.screen_error(error)
    }

    pub(super) fn sanitize<T: WireField + serde::Serialize>(
        &self,
        read: Read,
        output: T,
    ) -> Result<T, Error> {
        sanitize_output(read, output, &self.evidence)
    }

    pub(super) fn protected_output(
        &self,
        read: Read,
        output: &impl serde::Serialize,
        wire: &impl serde::Serialize,
    ) -> Result<(), Error> {
        let invalid = || self.screen(read.protected_invalid());
        let value = serde_json::to_value(output).map_err(|_| invalid())?;
        let mut bytes = Vec::new();
        wire.serialize(&mut serde_json::Serializer::with_formatter(
            &mut bytes,
            crate::quote::go_marshal::GoMarshal,
        ))
        .map_err(|_| invalid())?;
        if !self.evidence.go_peer_body_screen(&bytes).is_clean()
            || self.evidence.output_reflects(&value)
            || self.evidence.output_fields_reflect_with(&value, &|number| {
                protected_number(&self.evidence, number.as_str())
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn append_bounded<T: serde::Serialize>(
        &self,
        read: Read,
        retained: &mut usize,
        items: &mut Vec<T>,
        rows: Vec<T>,
    ) -> Result<(), Error> {
        let byte_limit = self.client.session.retained_byte_limit(CAP);
        for row in rows {
            let length = serde_json::to_vec(&row)
                .map_err(|_| self.invalid(read))?
                .len();
            *retained = retained
                .checked_add(length + 1)
                .ok_or_else(|| self.invalid(read))?;
            if *retained > byte_limit {
                return Err(self.invalid(read));
            }
            items.push(row);
        }
        Ok(())
    }

    pub(super) fn invalid(&self, read: Read) -> Error {
        self.screen(read.invalid())
    }

    pub(super) fn safe_identity(&self, id: &str, path_ids: PathIds) -> bool {
        path_ids.allows(id) && !self.evidence.id_reflects(id)
    }

    pub(super) fn evidence(&self) -> &Evidence {
        &self.evidence
    }

    pub(super) fn evidence_mut(&mut self) -> &mut Evidence {
        &mut self.evidence
    }

    pub(super) async fn get<T: WireField + serde::Serialize>(
        &mut self,
        read: Read,
        ids: &[&str],
    ) -> Result<T, Error> {
        self.decode(read, ids, |raw| {
            serde_json::from_str::<Field<T>>(raw)
                .map(|field| field.0)
                .map_err(|_| ())
        })
        .await
    }

    pub(super) async fn decode<T: serde::Serialize>(
        &mut self,
        read: Read,
        ids: &[&str],
        parse: impl FnOnce(&str) -> Result<T, ()>,
    ) -> Result<T, Error> {
        self.decode_with_sources(read, ids, &SourceSet::default(), parse)
            .await
    }

    pub(super) async fn decode_with_sources<T: serde::Serialize>(
        &mut self,
        read: Read,
        ids: &[&str],
        sources: &SourceSet,
        parse: impl FnOnce(&str) -> Result<T, ()>,
    ) -> Result<T, Error> {
        RawRead {
            session: &self.client.session,
            ctx: self.ctx,
            evidence: &mut self.evidence,
            project: self.project.as_deref(),
            gate: self
                .gate
                .as_deref()
                .map(|gate| gate as &dyn crate::wire::product::decision::Gate),
        }
        .request(read, ids, &[], &source_options(sources), parse)
        .await
    }

    pub(super) async fn page<T: WireField + serde::Serialize>(
        &mut self,
        read: Read,
        name: &str,
        page: i64,
        size: i64,
    ) -> Result<PagedList<T>, Error> {
        self.page_in(self.ctx, read, name, page, size, |_| Ok(()))
            .await
    }

    async fn page_in<T: WireField + serde::Serialize>(
        &mut self,
        ctx: &RequestContext,
        read: Read,
        name: &str,
        page: i64,
        size: i64,
        validate: fn(&str) -> Result<(), ()>,
    ) -> Result<PagedList<T>, Error> {
        let page = if page > 0 { page } else { DEFAULT_PAGE }.to_string();
        let size = if size > 0 { size } else { DEFAULT_PAGE_SIZE }.to_string();
        RawRead {
            session: &self.client.session,
            ctx,
            evidence: &mut self.evidence,
            project: self.project.as_deref(),
            gate: self
                .gate
                .as_deref()
                .map(|gate| gate as &dyn crate::wire::product::decision::Gate),
        }
        .request(
            read,
            &[],
            &[("name", name), ("page", &page), ("size", &size)],
            &source_options(&SourceSet::default()),
            |raw| {
                validate(raw)?;
                parse_page(
                    raw,
                    read.style == Style::Inventory,
                    read.id == "network.ListSecurityGroups",
                )
            },
        )
        .await
    }

    pub(super) async fn guard_in<T: serde::Serialize + PublicOutput>(
        &mut self,
        ctx: &RequestContext,
        read: Read,
        (ids, query): (&[&str], &[(&str, &str)]),
        options: &Options<'_>,
        parse: impl FnOnce(&str, &Evidence) -> Result<T, Error>,
    ) -> Result<(T, SourceSet), Error> {
        let scope = self.evidence.guard_reads();
        let response = RawRead {
            session: &self.client.session,
            ctx,
            evidence: &mut self.evidence,
            project: self.project.as_deref(),
            gate: self
                .gate
                .as_deref()
                .map(|gate| gate as &dyn crate::wire::product::decision::Gate),
        }
        .response(read, ids, query, options)
        .await?;
        drop(scope);
        bind_response(
            &response,
            read.id,
            options.receipt_class,
            &self.evidence,
            |body| {
                let text = raw::text(body, read, &self.evidence)?;
                decode_guarded(|| parse(&text, &self.evidence))
            },
        )
    }

    pub(super) async fn guarded_page<T: WireField + serde::Serialize + PublicOutput>(
        &mut self,
        ctx: &RequestContext,
        read: Read,
        page: i64,
        (sources, attempt_check): (&SourceSet, Option<AttemptCheck<'_>>),
        validate: fn(&str) -> Result<(), ()>,
    ) -> Result<(PagedList<T>, SourceSet), Error> {
        let page = page.to_string();
        let size = DEFAULT_PAGE_SIZE.to_string();
        self.guard_in(
            ctx,
            read,
            (&[], &[("name", ""), ("page", &page), ("size", &size)]),
            &Options {
                receipt_class: ReceiptClass::Page,
                attempt_check,
                ..Options::with_sources(sources)
            },
            |raw, evidence| {
                validate(raw)
                    .and_then(|()| parse_page(raw, read.style == Style::Inventory, false))
                    .map_err(|()| evidence.screen_error(read.invalid()))
            },
        )
        .await
    }

    pub(super) async fn complete_in<T: WireField + serde::Serialize + PublicOutput>(
        &mut self,
        ctx: &RequestContext,
        walk: Walk<T>,
        mut sources: SourceSet,
        attempt_check: Option<AttemptCheck<'_>>,
    ) -> Result<(Vec<T>, SourceSet), Error> {
        let Walk {
            read,
            invalid_read,
            path_ids,
            identity,
            validate,
        } = walk;
        let mut items = Vec::new();
        let mut pages = SourceSet::default();
        let mut seen = HashSet::new();
        let mut metadata = None;
        for page in 1..=MAX_PAGES {
            let (out, proof) = self
                .guarded_page::<T>(ctx, read, page, (&sources, attempt_check), validate)
                .await?;
            sources.extend(&proof);
            pages.extend(&proof);
            let invalid = || self.invalid(invalid_read);
            let current = (out.total_page, out.total_item, out.page_size);
            let count = i64::try_from(out.items.len()).map_err(|_| invalid())?;
            if out.page != page
                || out.page_size <= 0
                || !(0..=MAX_PAGES).contains(&out.total_page)
                || !(0..=MAX_ROWS).contains(&out.total_item)
                || count > out.page_size
                || count > DEFAULT_PAGE_SIZE
                || (out.total_item > 0 && (out.total_page == 0 || count == 0))
                || *metadata.get_or_insert(current) != current
            {
                return Err(invalid());
            }
            for item in &out.items {
                let id = identity(item);
                if !self.safe_identity(id, path_ids) || !seen.insert(id.to_owned()) {
                    return Err(invalid());
                }
            }
            items.extend(out.items);
            let received = i64::try_from(items.len()).map_err(|_| invalid())?;
            if received > out.total_item {
                return Err(invalid());
            }
            if page >= out.total_page {
                if received != out.total_item
                    || seen.iter().any(|id| !self.safe_identity(id, path_ids))
                {
                    return Err(invalid());
                }
                return Ok((items, pages));
            }
        }
        Err(self.invalid(invalid_read))
    }

    pub(super) fn sanitize_page<T: WireField + serde::Serialize>(
        &self,
        read: Read,
        page: PagedList<T>,
    ) -> Result<PagedList<T>, Error> {
        let mut metadata = [page.page, page.page_size, page.total_page, page.total_item];
        if metadata.iter().any(|value| {
            protected_number(&self.evidence, &value.to_string())
                || self.evidence.integer_output_reflects(*value)
        }) || !metadata
            .iter_mut()
            .all(|value| value.redact(&self.evidence))
        {
            return Err(self.invalid(read));
        }
        Ok(PagedList {
            items: self.sanitize(read, page.items)?,
            ..page
        })
    }
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(super) fn sanitize_output<T: WireField + serde::Serialize>(
    read: Read,
    mut output: T,
    evidence: &Evidence,
) -> Result<T, Error> {
    let value = serde_json::to_value(&output).map_err(|_| evidence.screen_error(read.invalid()))?;
    if output.identifiers_reflect(evidence)
        || evidence.output_fields_reflect_with(&value, &|number| {
            protected_number(evidence, number.as_str())
        })
    {
        return Err(evidence.screen_error(read.invalid()));
    }
    if output.redact(evidence) {
        Ok(output)
    } else {
        Err(evidence.screen_error(read.invalid()))
    }
}

fn protected_number(evidence: &Evidence, text: &str) -> bool {
    let credentials = evidence.credentials();
    if credentials.has_numeric_product_credential() {
        return true;
    }
    let hex = data_encoding::HEXLOWER.encode(text.as_bytes());
    credentials.contains_exact(&hex, true)
}

pub(super) fn objects(text: &str) -> Result<BTreeMap<String, &RawValue>, ()> {
    serde_json::from_str::<Option<_>>(text)
        .map(Option::unwrap_or_default)
        .map_err(|_| ())
}

pub(super) fn field<T: WireField>(
    fields: &BTreeMap<String, &RawValue>,
    key: &str,
) -> Result<T, ()> {
    let mut matches = fields.keys().filter(|name| field_matches(name, key));
    if let Some(matched) = matches.next()
        && (matches.next().is_some() || guarded_decoding() && matched != key)
    {
        return Err(());
    }
    fields
        .get(key)
        .map(|raw| {
            serde_json::from_str::<Field<T>>(raw.get())
                .map(|field| field.0)
                .map_err(|_| ())
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

fn parse_page<T: WireField>(
    raw: &str,
    guarded: bool,
    lenient_rows: bool,
) -> Result<PagedList<T>, ()> {
    let fields = objects(raw)?;
    let list: Option<Vec<T>> = if lenient_rows {
        crate::model::wire::decode_lenient(|| field(&fields, "listData"))?
    } else {
        field(&fields, "listData")?
    };
    let page: Option<i64> = field(&fields, "page")?;
    let size: Option<i64> = field(&fields, "pageSize")?;
    let pages: Option<i64> = field(&fields, "totalPage")?;
    let total: Option<i64> = field(&fields, "totalItem")?;
    if guarded {
        let (Some(items), Some(page), Some(size), Some(pages), Some(total)) =
            (&list, page, size, pages, total)
        else {
            return Err(());
        };
        let count = i64::try_from(items.len()).map_err(|_| ())?;
        if page < 1
            || size < 1
            || pages < 0
            || total < count
            || count > size
            || (count > 0 && pages < page)
            || (total == 0 && pages > 1)
        {
            return Err(());
        }
    }
    Ok(PagedList {
        items: list.unwrap_or_default(),
        page: page.unwrap_or_default(),
        page_size: size.unwrap_or_default(),
        total_page: pages.unwrap_or_default(),
        total_item: total.unwrap_or_default(),
    })
}
