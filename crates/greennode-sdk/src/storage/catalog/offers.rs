use std::collections::HashMap;

use super::{CatalogDetail, TYPES, monthly, resolve};
use crate::model::wire::WireField;
use crate::storage::wire::error;
use crate::storage::{Client, ListProjectTypesOutput, ProjectOffer};
use crate::wire::product::evidence::Evidence;
use crate::{Error, ErrorClass, List, RequestContext};

impl Client {
    pub(super) async fn read_project_types(
        &self,
        ctx: &RequestContext,
        region: &str,
    ) -> Result<ListProjectTypesOutput, Box<Error>> {
        self.validate_catalog_region(TYPES, region)?;
        let mut evidence = Evidence::new();
        let region = self
            .resolve_region(ctx, TYPES, region, &mut evidence)
            .await?;
        let id = &region.region_id;
        let (
            CatalogDetail {
                mut types,
                selection,
            },
            proof,
        ) = self
            .read_catalog(ctx, TYPES, (id, &region.sources), &mut evidence)
            .await?
            .into_checked_parts(&evidence)?;
        let mut sources = region.sources;
        sources.extend(proof.sources()?);
        let monthly = monthly(TYPES, &selection)?;
        let mut titles = HashMap::new();
        for purchase in &selection.purchases {
            titles.entry(purchase.id).or_insert(purchase.title.as_str());
        }
        let purchase_title = |id| titles.get(&id).copied().unwrap_or_default();
        let limit = self.session.retained_byte_limit(32 << 20);
        let mut remaining = limit;
        for resource in types.iter().flat_map(|kind| &kind.billable_resources) {
            let bytes = std::mem::size_of::<ProjectOffer>()
                .saturating_add(purchase_title(resource.purchase_type_id).len())
                .saturating_add(resource.price_key.len())
                .saturating_add("VND".len());
            remaining =
                remaining.checked_sub(bytes).ok_or_else(|| {
                    Box::new(Error::new(ErrorClass::EstimateLimit).with_local_diagnostic(
                        "storage project offers exceed the retained byte limit",
                    ))
                })?;
        }
        for kind in &mut types {
            kind.offers.reserve_exact(kind.billable_resources.len());
            for resource in &kind.billable_resources {
                let mut offer = ProjectOffer {
                    purchase_type_id: resource.purchase_type_id,
                    purchase_type_name: purchase_title(resource.purchase_type_id).into(),
                    price_key: resource.price_key.clone(),
                    period: resource.period,
                    min_quota_gb: selection.min_quota,
                    max_quota_gb: selection.max_quota,
                    ..ProjectOffer::default()
                };
                if kind.status == 1
                    && kind.allow_period.contains(&1)
                    && monthly.is_some_and(|row| row.id == resource.purchase_type_id)
                {
                    let spec = resolve(
                        TYPES,
                        &selection,
                        &kind.name,
                        selection.min_quota,
                        &evidence,
                    )?;
                    let quote = self
                        .submit_quote(ctx, TYPES, (id, &sources), (spec, None), &mut evidence)
                        .await?
                        .into_checked(&evidence)?;
                    offer.quoted_quota_gb = spec.quota;
                    offer.monthly_price = quote.monthly_price;
                    offer.currency = quote.currency;
                }
                kind.offers.push(offer);
            }
        }
        if !types.redact(&evidence) {
            return Err(error(
                TYPES,
                "InvalidResponse",
                "invalid catalog response; body withheld",
                &evidence,
            ));
        }
        Ok(List { items: types })
    }
}
