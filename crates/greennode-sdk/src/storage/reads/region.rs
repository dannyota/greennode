use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use super::*;
use crate::go_text::go_upper;
use crate::quote::catalog::{StorageRegion, storage_region_name};
use crate::storage::wire::{ListGuard, invalid_input};
use crate::wire::product::{
    guard::{CachedValue, Guarded, SourceSet, decide_with_sources},
    output::{FieldScan, PublicOutput},
};

impl Client {
    pub(in crate::storage) fn validate_catalog_region(
        &self,
        op: &str,
        region: &str,
    ) -> Result<(), Box<Error>> {
        if storage_region_name(&self.configured_region, region).is_none() {
            return Err(invalid_input(&format!(
                "{op} requires Region a supported config region or an explicit storage region"
            )));
        }
        Ok(())
    }

    pub(in crate::storage) async fn resolve_region(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        region: &str,
        evidence: &mut Evidence,
    ) -> Result<ResolvedRegion, Box<Error>> {
        evidence.absorb(self.session.configured_credentials());
        let name = storage_region_name(&self.configured_region, region).ok_or_else(|| {
            invalid_input_with_evidence(
                &format!("{op} requires Region an explicit vStorage region when the config region has no default"),
                evidence,
            )
        })?;
        if !region.is_empty() && evidence.id_reflects(region) {
            return Err(invalid_input_with_evidence(
                &format!("{op} requires Region"),
                evidence,
            ));
        }
        if let Some(row) = self.cached_region(&name, evidence)? {
            return Ok(row);
        }
        let request = Read {
            list_guard: Some(ListGuard::Catalog(op)),
            ..REGIONS
        };
        let rows = request
            .source(self, ctx, None, false, evidence, |found, evidence| {
                let rows = decode_region_list(found, op, evidence)?.unwrap_or_default();
                validate_region_catalogue(rows, op, evidence)
            })
            .await?;
        if !region.is_empty() && evidence.id_reflects(region) {
            return Err(invalid_input_with_evidence(
                &format!("{op} requires Region"),
                evidence,
            ));
        }
        let selected = self.cache_selected_region(&name, rows, evidence)?;
        selected.ok_or_else(|| {
            invalid_input_with_evidence(
                &format!("{op} requires Region a known vStorage region"),
                evidence,
            )
        })
    }
    pub(in crate::storage) fn cached_region(
        &self,
        name: &str,
        evidence: &mut Evidence,
    ) -> Result<Option<ResolvedRegion>, Box<Error>> {
        let cached = self
            .regions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(catalog) = cached.as_ref() else {
            return Ok(None);
        };
        let (rows, proof) = catalog.get();
        let Some(row) = rows.get(name) else {
            return Ok(None);
        };
        let sources = proof.sources(evidence)?;
        let region = decide_with_sources(evidence, &sources, |_| row.clone())?;
        Ok(Some(ResolvedRegion::new(region, sources)))
    }

    pub(in crate::storage) fn cache_selected_region(
        &self,
        name: &str,
        regions: Guarded<ValidatedRegionRows>,
        evidence: &Evidence,
    ) -> Result<Option<ResolvedRegion>, Box<Error>> {
        let sources = regions.sources()?.clone();
        let cached = regions
            .try_map(evidence, |regions| {
                let mut rows = HashMap::new();
                for row in regions.0 {
                    let id = go_upper(&row.id);
                    let name = go_upper(&row.name);
                    let row = StorageRegion {
                        region_id: row.id,
                        region_name: row.name,
                    };
                    if name != id {
                        rows.insert(name, row.clone());
                    }
                    rows.insert(id, row);
                }
                Ok(rows)
            })?
            .into_cached()?;
        let Some(selected) = cached.get().0.get(name).cloned() else {
            return Ok(None);
        };
        *self
            .regions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(cached));
        Ok(Some(ResolvedRegion::new(selected, sources)))
    }
}

pub(in crate::storage) type RegionCatalog = CachedValue<HashMap<String, StorageRegion>>;

pub(in crate::storage) struct ResolvedRegion {
    pub(in crate::storage) region_id: String,
    pub(in crate::storage) region_name: String,
    pub(in crate::storage) sources: SourceSet,
}

impl ResolvedRegion {
    fn new(region: StorageRegion, sources: SourceSet) -> Self {
        Self {
            region_id: region.region_id,
            region_name: region.region_name,
            sources,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub(crate) struct ValidatedRegionRows(Vec<Region>);

impl PublicOutput for ValidatedRegionRows {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.0.public_reflects(scan, identifier)
    }
}

impl ValidatedRegionRows {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

pub(crate) fn decode_catalogue_regions(
    raw: &RawValue,
    evidence: &Evidence,
) -> Result<ValidatedRegionRows, Box<Error>> {
    let op = REGIONS.id;
    let envelope = Read {
        list_guard: Some(ListGuard::Catalog(op)),
        ..REGIONS
    }
    .decode(raw.get(), true, evidence)?;
    let rows = decode_region_list(envelope, op, evidence).map_err(|error| {
        let class = error.api_error().and_then(|api| {
            crate::quote::catalog::storage::storage_refusal_class(api.code().parse().ok())
        });
        match class {
            Some(class) => Box::new(Error::new(class).with_cause(*error)),
            None => error,
        }
    })?;
    let rows = rows.ok_or_else(|| {
        error(
            op,
            "InvalidResponse",
            "invalid discovery response; body withheld",
            evidence,
        )
    })?;
    validate_region_catalogue(rows, op, evidence)
}

fn decode_region_list(
    found: Envelope,
    op: &'static str,
    evidence: &Evidence,
) -> Result<Option<Vec<Region>>, Box<Error>> {
    found.require_success(REGIONS.id, evidence)?;
    found.complete(op, evidence)?;
    found
        .list()
        .map(|raw| decode_list::<Region>(raw, &REGION_FIELDS, FieldNames::Canonical, op, evidence))
        .transpose()
}

fn validate_region_catalogue(
    rows: Vec<Region>,
    op: &'static str,
    evidence: &Evidence,
) -> Result<ValidatedRegionRows, Box<Error>> {
    let mut aliases = HashSet::new();
    for row in &rows {
        let id = go_upper(&row.id);
        let name = go_upper(&row.name);
        if id.is_empty() || name.is_empty() {
            return Err(invalid_input_with_evidence(
                &format!("{op}: invalid vStorage region catalog"),
                evidence,
            ));
        }
        if !PathIds::Strict.allows(&row.id)
            || row.id.len() > 128
            || evidence.id_reflects(&row.id)
            || evidence.text_reflects(&row.name)
            || (name != id && !aliases.insert(name))
            || !aliases.insert(id)
        {
            return Err(error(
                op,
                "InvalidResponse",
                "invalid discovery response; body withheld",
                evidence,
            ));
        }
    }
    Ok(ValidatedRegionRows(rows))
}
