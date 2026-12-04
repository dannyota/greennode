use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::pricing::{GetQuoteInput, GetQuoteOutput};
use crate::quote::input;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet},
    operation::RefusedGuard,
};
use crate::{Failure, RequestContext};

use super::inventory::response_id;
use super::wire::{failure, invalid, screen};
use super::{Client, path_id};

/// Parameters for the price of a new volume.
#[derive(Clone, Default)]
pub struct CreateVolumeInput {
    /// Volume name, ignored by the quote.
    pub name: String,
    /// Target zone.
    pub zone_id: String,
    /// Requested size in GB.
    pub size: i64,
    /// Selected volume type.
    pub volume_type_id: String,
    /// Optional encryption key.
    pub encryption_type_id: String,
    /// Automatic renewal selection, ignored by the quote.
    pub auto_renew: bool,
    /// Maximum price, ignored by the quote.
    pub max_price: f64,
    /// Settlement selection, ignored by the quote.
    pub no_wait: bool,
}

crate::error::debug_record!(CreateVolumeInput {
    name,
    zone_id,
    size,
    volume_type_id,
    encryption_type_id,
    auto_renew,
    max_price,
    no_wait
});

/// Parameters for the price of growing an existing volume.
#[derive(Clone, Default)]
pub struct ResizeVolumeInput {
    /// Volume UUID.
    pub volume_id: String,
    /// New size in GB.
    pub size: i64,
    /// Maximum price, ignored by the quote.
    pub max_price: f64,
    /// Settlement selection, ignored by the quote.
    pub no_wait: bool,
}

crate::error::debug_record!(ResizeVolumeInput {
    volume_id,
    size,
    max_price,
    no_wait
});

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Quotes a new volume without placing an order.
    pub async fn quote_create_volume(
        &self,
        ctx: &RequestContext,
        volume: CreateVolumeInput,
    ) -> Result<GetQuoteOutput, Failure<GetQuoteOutput>> {
        crate::wire::product::exit::finish!("volume.QuoteCreateVolume", async {
            crate::wire::product::exit::record_origins!(self.session, volume, CreateVolumeInput; name, zone_id, size, volume_type_id, encryption_type_id, auto_renew, max_price, no_wait);
            let quote = create_quote("volume.QuoteCreateVolume", &volume).map_err(failure)?;
            let empty = SourceSet::default();
            self.request_volume_quote_using(ctx, quote, &mut Evidence::new(), &empty)
                .await
                .map_err(failure)
        })
    }

    /// Reads the current size and type, then quotes a grow without resizing the volume.
    pub async fn quote_resize_volume(
        &self,
        ctx: &RequestContext,
        input: ResizeVolumeInput,
    ) -> Result<GetQuoteOutput, Failure<GetQuoteOutput>> {
        crate::wire::product::exit::finish!("volume.QuoteResizeVolume", async {
            crate::wire::product::exit::record_origins!(self.session, input, ResizeVolumeInput; volume_id, size, max_price, no_wait);
            const OP: &str = "volume.QuoteResizeVolume";
            if input.size == 0 {
                return Err(failure(invalid(
                    "vngcloud: invalid input: volume.QuoteResizeVolume requires Size",
                )));
            }
            path_id(OP, "VolumeID", &input.volume_id).map_err(failure)?;
            let mut evidence = Evidence::new();
            self.guard_body(ctx, &mut evidence, &json!([input.volume_id, input.size]))
                .map_err(failure)?;
            let current = self
                .volume_source(ctx, &input.volume_id, &mut evidence)
                .await
                .map_err(|error| {
                    if error.class() == crate::ErrorClass::Api
                        && error.detail::<RefusedGuard>().is_some()
                    {
                        failure(Box::new(
                            crate::Error::new(crate::ErrorClass::InvalidInput).with_cause(*error),
                        ))
                    } else {
                        failure(error)
                    }
                })?;
            let volume = current.recheck(&evidence).map_err(failure)?;
            self.guard_body(
                ctx,
                &mut evidence,
                &json!([volume.size, volume.volume_type_id]),
            )
            .map_err(failure)?;
            let quote = current
                .try_map(&evidence, |volume| {
                    resize_bodies(OP, &input, &volume).map(|(_, _, quote)| quote)
                })
                .map_err(failure)?;
            let sources = quote.sources().map_err(failure)?.clone();
            let quote = quote.into_checked(&evidence).map_err(failure)?;
            self.request_volume_quote_using(ctx, quote, &mut evidence, &sources)
                .await
                .map_err(failure)
        })
    }

    pub(super) async fn request_volume_quote_source(
        &self,
        ctx: &RequestContext,
        quote: GetQuoteInput,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<Guarded<GetQuoteOutput>, Box<crate::Error>> {
        self.guard_body(ctx, evidence, &json!(quote.resource_info))?;
        let output = self
            .pricing
            .quote_source(ctx, quote, evidence, sources)
            .await
            .map_err(|error| Box::new(error.into_parts().0))?;
        if evidence.serialized_output_reflects(output.recheck(evidence)?) {
            return Err(Box::new(super::wire::api(
                "pricing.GetQuote",
                Some(200),
                "InvalidResponse",
                "volume response withheld",
            )));
        }
        Ok(output)
    }

    pub(super) async fn request_volume_quote_using(
        &self,
        ctx: &RequestContext,
        quote: GetQuoteInput,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<GetQuoteOutput, Box<crate::Error>> {
        self.guard_body(ctx, evidence, &json!(quote.resource_info))?;
        let output = self
            .pricing
            .quote_with_sources(ctx, quote, evidence, sources)
            .await
            .map_err(|error| Box::new(error.into_parts().0))?;
        screen(evidence, output, "pricing.GetQuote")
    }
}

pub(super) fn create_quote(
    op: &str,
    volume: &CreateVolumeInput,
) -> Result<GetQuoteInput, Box<crate::Error>> {
    if volume.zone_id.is_empty() || volume.size == 0 || volume.volume_type_id.is_empty() {
        return Err(invalid(format!(
            "vngcloud: invalid input: {op} requires ZoneID, Size and VolumeTypeID"
        )));
    }
    if volume.size < 0 {
        return Err(invalid(format!(
            "vngcloud: invalid input: {op}: Size must be greater than 0"
        )));
    }
    path_id(op, "VolumeTypeID", &volume.volume_type_id)?;
    if !volume.encryption_type_id.is_empty() && !response_id(&volume.encryption_type_id) {
        return Err(invalid(format!(
            "vngcloud: invalid input: {op} requires EncryptionTypeID to match ^[A-Za-z0-9_-]+$"
        )));
    }
    let body = input::volume(
        &volume.zone_id,
        &volume.volume_type_id,
        volume.size,
        &volume.encryption_type_id,
    );
    let details = body
        .get("resourceInfo")
        .and_then(Value::as_object)
        .map(|info| {
            info.iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        });
    Ok(GetQuoteInput {
        resource_type: "volume".into(),
        action: "create".into(),
        resource_info: details,
    })
}

pub(super) fn resize_bodies(
    op: &str,
    input: &ResizeVolumeInput,
    volume: &super::Volume,
) -> Result<(u64, Value, GetQuoteInput), Box<crate::Error>> {
    let size = u64::try_from(input.size)
        .ok()
        .filter(|size| *size > volume.size)
        .ok_or_else(|| {
            invalid(format!(
                "vngcloud: invalid input: {op}: Size must be greater than the current size"
            ))
        })?;
    if !response_id(&volume.volume_type_id) {
        return Err(super::wire::shape(
            "volume.GetVolume",
            super::wire::DETAIL_SHAPE,
        ));
    }
    let mut details = BTreeMap::from([
        ("newSize".into(), json!(input.size)),
        ("newVolumeTypeId".into(), json!(volume.volume_type_id)),
    ]);
    let body = json!(details);
    details.insert("volumeId".into(), json!(input.volume_id));
    Ok((
        size,
        body,
        GetQuoteInput {
            resource_type: "volume".into(),
            action: "resize".into(),
            resource_info: Some(details),
        },
    ))
}
