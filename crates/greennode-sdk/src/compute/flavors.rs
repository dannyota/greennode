use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet, decide_with_sources},
};
use crate::{Failure, List, RequestContext};

use super::wire::{Read, ReadStyle, invalid_input};
use super::*;

const ZONES: Read = Read::new(
    "compute.ListFlavorZones",
    "v1/{}/flavor_zones/product",
    ReadStyle::Plain,
);
const FLAVORS: Read = Read::new("compute.ListFlavors", "v1/{}/{}/flavors", ReadStyle::Plain);

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Lists flavor zones, optionally selecting one network zone.
    pub async fn list_flavor_zones(
        &self,
        ctx: &RequestContext,
        input: ListFlavorZonesInput,
    ) -> Result<ListFlavorZonesOutput, Failure<ListFlavorZonesOutput>> {
        crate::wire::product::exit::finish!("compute.ListFlavorZones", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListFlavorZonesInput; zone_id);
            let mut evidence = Evidence::new();
            let mut zones: Vec<FlavorZone> = self
                .read_with_sources(
                    ctx,
                    &ZONES,
                    &[],
                    "flavorZones",
                    &mut evidence,
                    &SourceSet::default(),
                )
                .await?;
            if !input.zone_id.is_empty() {
                zones.retain(|row| row.zone_id == input.zone_id);
            }
            Ok(List {
                items: ZONES.retain(zones, &evidence)?,
            })
        })
    }

    /// Lists flavors in the selected flavor zone or throughout the selected network zone.
    pub async fn list_flavors(
        &self,
        ctx: &RequestContext,
        input: ListFlavorsInput,
    ) -> Result<ListFlavorsOutput, Failure<ListFlavorsOutput>> {
        crate::wire::product::exit::finish!("compute.ListFlavors", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListFlavorsInput; flavor_zone_id, zone_id, name);
            if input.flavor_zone_id.is_empty() == input.zone_id.is_empty() {
                return Err(failure(invalid_input(
                    "compute.ListFlavors requires exactly one of FlavorZoneID and ZoneID",
                )));
            }
            let mut evidence = Evidence::new();
            let empty = SourceSet::default();
            let mut zone_proof = None;
            let ids = if input.flavor_zone_id.is_empty() {
                let zones: Guarded<Vec<FlavorZone>> = self
                    .read_source(
                        ctx,
                        &ZONES,
                        &[],
                        &mut evidence,
                        (&empty, ReceiptClass::Ordinary),
                        |envelope, evidence| envelope.field("flavorZones", &ZONES, evidence),
                    )
                    .await?;
                let (zones, proof) = zones
                    .into_checked_parts(&evidence)
                    .map_err(|error| failure(*error))?;
                zone_proof = Some(proof);
                zones
                    .into_iter()
                    .filter(|zone| zone.zone_id == input.zone_id)
                    .map(|zone| zone.id)
                    .collect()
            } else {
                vec![input.flavor_zone_id]
            };
            let sources = zone_proof
                .as_ref()
                .map_or(Ok(&empty), Guarded::sources)
                .map_err(|error| failure(*error))?;
            let mut items = Vec::new();
            for id in ids {
                FLAVORS.path("FlavorZoneID", &id).map_err(failure)?;
                let flavors: Vec<Flavor> = self
                    .read_with_sources(ctx, &FLAVORS, &[&id], "flavors", &mut evidence, sources)
                    .await?;
                for mut flavor in flavors
                    .into_iter()
                    .filter(|row| input.name.is_empty() || row.name == input.name)
                {
                    if flavor.flavor_zone_id.is_empty() {
                        flavor.flavor_zone_id.clone_from(&id);
                    }
                    if flavor.zone_id.is_empty() {
                        flavor.zone_id.clone_from(&input.zone_id);
                    }
                    items.push(flavor);
                }
            }
            decide_with_sources(&evidence, sources, |decision| {
                Ok(List {
                    items: FLAVORS.retain(items, decision.evidence())?,
                })
            })
            .map_err(|error| failure(*error))?
        })
    }
}
