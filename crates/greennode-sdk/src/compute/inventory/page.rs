use super::*;
use crate::model::wire::WireField;

pub(super) fn incomplete_server_inventory<O>(evidence: &Evidence) -> Failure<O> {
    failure(evidence.screen_error(crate::compute::wire::invalid_input(
        "compute.CreateServer: incomplete server inventory",
    )))
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
pub(in crate::compute) fn parse_page<T: WireField, O>(
    envelope: Envelope,
    read: &Read,
    evidence: &Evidence,
    strict: bool,
    guard: bool,
) -> Result<PagedList<T>, Failure<O>> {
    let incomplete = || incomplete_server_inventory(evidence);
    if guard
        && envelope.has_multiple_fields(&[
            "listData",
            "data",
            "items",
            "content",
            "results",
            "projects",
            "regions",
            "zones",
            "quotas",
            "quotaUsed",
            "volumeTypes",
            "volumeTypeZones",
        ])
    {
        return Err(incomplete());
    }
    let decode_error = |error: Failure<O>| {
        if guard
            && error
                .error()
                .detail::<crate::wire::product::operation::RefusedGuard>()
                .is_none()
        {
            incomplete()
        } else {
            error
        }
    };
    let items: Option<Vec<T>> = envelope
        .field("listData", read, evidence)
        .map_err(decode_error)?;
    let metadata = |name| {
        envelope
            .field::<Option<i64>, O>(name, read, evidence)
            .map_err(decode_error)
    };
    let page = metadata("page")?;
    let page_size = metadata("pageSize")?;
    let total_page = metadata("totalPage")?;
    let total_item = metadata("totalItem")?;
    if guard {
        for (alias, canonical) in [
            ("size", page_size),
            ("totalPages", total_page),
            ("totalItems", total_item),
            ("total", total_item),
        ] {
            let value = metadata(alias)?;
            if envelope.has_field(alias) && (value.is_none() || value != canonical) {
                return Err(incomplete());
            }
        }
    }
    if guard
        && (items.is_none()
            || page.is_none_or(|page| page < 1)
            || page_size.is_none_or(|size| size < 1)
            || total_page.is_none_or(|pages| pages < 0)
            || total_item.is_none_or(|total| total < 0))
    {
        return Err(incomplete());
    }
    if strict && !guard && !valid_page(items.as_deref(), page, page_size, total_page, total_item) {
        return Err(failure(read.invalid(evidence)));
    }
    Ok(PagedList {
        items: items.unwrap_or_default(),
        page: page.unwrap_or_default(),
        page_size: page_size.unwrap_or_default(),
        total_page: total_page.unwrap_or_default(),
        total_item: total_item.unwrap_or_default(),
    })
}

fn valid_page<T>(
    items: Option<&[T]>,
    page: Option<i64>,
    size: Option<i64>,
    pages: Option<i64>,
    total: Option<i64>,
) -> bool {
    let (Some(items), Some(page), Some(size), Some(pages), Some(total)) =
        (items, page, size, pages, total)
    else {
        return false;
    };
    let count = i64::try_from(items.len()).unwrap_or(i64::MAX);
    (page > 0 || (page == 0 && pages == 0 && total == 0))
        && size > 0
        && pages >= 0
        && total >= count
        && count <= size
        && (count == 0 || pages >= page)
        && (total != 0 || pages <= 1)
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
pub(super) fn retain_page<T: WireField, O>(
    mut page: PagedList<T>,
    read: &Read,
    evidence: &Evidence,
) -> Result<PagedList<T>, Failure<O>> {
    read.retain(page.page, evidence)?;
    read.retain(page.page_size, evidence)?;
    read.retain(page.total_page, evidence)?;
    read.retain(page.total_item, evidence)?;
    page.items = read.retain(page.items, evidence)?;
    Ok(page)
}
