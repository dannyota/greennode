use super::{
    Catalog, ENCRYPTIONS, PARENTS, TYPES, array, catalogue_operands, exact, unique, wire_field,
};
use crate::wire::product::guard::{Guarded, SourceSet};
use crate::{Error, quote::request::invalid, wire::product::options::PathIds};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

const PARENTS_ROUTE: &str = "v1/{}/volume_type_zones";
const TYPES_ROUTE: &str = "v1/{}/{}/volume_types";
const ENCRYPTIONS_ROUTE: &str = "v1/{}/volumes/encryption_types";

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(default, rename_all = "camelCase")]
#[allow(dead_code, reason = "Shared volume-zone fields for service ports")]
pub(crate) struct ParentZone {
    #[serde(deserialize_with = "wire_field")]
    pub(crate) uuid: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) name: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) zone_type: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) is_default: bool,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) description: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) is_enabled: bool,
    #[serde(rename = "openstackZone")]
    #[serde(deserialize_with = "wire_field")]
    pub(crate) openstack_zone: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) ip_ranges: Option<Vec<String>>,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) server_count: i64,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) volume_count: i64,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(default)]
#[derive(Default)]
#[allow(dead_code, reason = "Shared fields for service ports")]
pub(crate) struct VolumeParent {
    #[serde(deserialize_with = "wire_field")]
    pub(crate) id: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) name: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) description: String,
    pub(crate) zone: Option<ParentZone>,
}

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct VolumeType {
    #[serde(deserialize_with = "wire_field")]
    pub(crate) id: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) volume_type_id: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) name: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) iops: i64,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) max_size: i64,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) min_size: i64,
    #[serde(rename = "throughPut")]
    #[serde(deserialize_with = "wire_field")]
    pub(crate) throughput: i64,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) zone_id: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) volume_type_zone_id: String,
}

impl VolumeType {
    pub(crate) fn quote_id(&self) -> &str {
        if self.volume_type_id.is_empty() {
            &self.id
        } else {
            &self.volume_type_id
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(default, rename_all = "camelCase")]
#[allow(dead_code, reason = "Shared fields for service ports")]
pub(crate) struct Encryption {
    #[serde(deserialize_with = "wire_field")]
    pub(crate) id: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) name: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) value: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) display_key: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) key: String,
    #[serde(deserialize_with = "wire_field")]
    pub(crate) description: String,
}

pub(in crate::quote) fn decode_volume_parents(
    validation_op: &'static str,
    raw: &serde_json::value::RawValue,
) -> Result<(Vec<VolumeParent>, usize), Box<Error>> {
    let raw = super::value(validation_op, raw)?;
    let rows: Vec<VolumeParent> = array(
        validation_op,
        &raw,
        Some("volumeTypeZones"),
        &["id", "name", "description", "zone"],
    )?;
    unique(
        validation_op,
        rows.iter().map(|row| row.id.as_str()),
        PathIds::Strict,
    )?;
    for row in raw
        .get("volumeTypeZones")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(zone) = row.get("zone").and_then(Value::as_object) {
            exact(
                validation_op,
                zone,
                &[
                    "uuid",
                    "name",
                    "zoneType",
                    "isDefault",
                    "description",
                    "isEnabled",
                    "openstackZone",
                    "ipRanges",
                    "serverCount",
                    "volumeCount",
                ],
            )?;
        }
    }
    let count = rows.len();
    Ok((rows, count))
}

impl Catalog<'_> {
    pub(crate) async fn volume_parents(
        &mut self,
        project: &str,
        validation_op: &'static str,
    ) -> Result<Vec<VolumeParent>, Box<Error>> {
        self.guard_catalogue(
            super::Request {
                operation: PARENTS,
                template: PARENTS_ROUTE,
                product: super::Product::Regional,
                path: &[project],
                query: &[],
                body: None,
            },
            validation_op,
            super::CatalogueGuard::Retained,
            |raw| decode_volume_parents(validation_op, raw),
        )
        .await?
        .into_checked(&self.evidence)
    }

    pub(crate) async fn volume_parents_source(
        &mut self,
        project: &str,
        validation_op: &'static str,
        sources: &SourceSet,
    ) -> Result<Guarded<Vec<VolumeParent>>, Box<Error>> {
        self.guard_source(
            super::Request {
                operation: PARENTS,
                template: PARENTS_ROUTE,
                product: super::Product::Regional,
                path: &[project],
                query: &[],
                body: None,
            },
            validation_op,
            sources,
            |raw| decode_volume_parents(validation_op, raw),
        )
        .await
    }

    pub(crate) async fn volume_types(
        &mut self,
        project: &str,
        parent: &str,
        details: bool,
        validation_op: &'static str,
    ) -> Result<Vec<VolumeType>, Box<Error>> {
        let raw = self
            .regional(TYPES, validation_op, TYPES_ROUTE, &[project, parent], &[])
            .await?;
        let rows = decode_volume_types(validation_op, &raw, parent, details)?;
        self.rows(rows.len())?;
        self.retain_operands(TYPES, &rows)?;
        Ok(rows)
    }

    pub(crate) async fn volume_types_source(
        &mut self,
        project: &str,
        parent: &str,
        validation_op: &'static str,
        sources: &SourceSet,
    ) -> Result<Guarded<Vec<VolumeType>>, Box<Error>> {
        self.read_volume_types_source(project, parent, true, validation_op, sources)
            .await
    }

    async fn read_volume_types_source(
        &mut self,
        project: &str,
        parent: &str,
        details: bool,
        validation_op: &'static str,
        sources: &SourceSet,
    ) -> Result<Guarded<Vec<VolumeType>>, Box<Error>> {
        self.guard_source(
            super::Request {
                operation: TYPES,
                template: TYPES_ROUTE,
                product: super::Product::Regional,
                path: &[project, parent],
                query: &[],
                body: None,
            },
            validation_op,
            sources,
            |raw| {
                let raw = super::value(validation_op, raw)?;
                let rows = decode_volume_types(validation_op, &raw, parent, details)?;
                let count = rows.len();
                Ok((rows, count))
            },
        )
        .await
    }

    pub(crate) async fn volume_catalog(
        &mut self,
        project: &str,
    ) -> Result<Vec<VolumeType>, Box<Error>> {
        let mut disks = DiskCatalog::default();
        for parent in self.volume_parents(project, PARENTS).await? {
            disks.extend(self.volume_types(project, &parent.id, false, TYPES).await?)?;
        }
        Ok(disks.rows)
    }

    pub(crate) async fn volume_catalog_source(
        &mut self,
        project: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<Vec<VolumeType>>, Box<Error>> {
        let parents = self
            .volume_parents_source(project, PARENTS, sources)
            .await?;
        let mut lookup_sources = sources.clone();
        lookup_sources.extend(parents.sources()?);
        let mut proofs = Vec::new();
        let mut disks = DiskCatalog::default();
        for parent in parents.recheck(&self.evidence)? {
            let types = self
                .read_volume_types_source(project, &parent.id, false, TYPES, &lookup_sources)
                .await?;
            let proof = types.try_map(&self.evidence, |rows| disks.extend(rows))?;
            proofs.push(proof);
        }
        let mut disks = parents.try_map(&self.evidence, |_| Ok(disks.rows))?;
        for proof in proofs {
            disks = disks.with_proofs_of(&proof);
        }
        Ok(disks)
    }

    pub(crate) async fn encryptions(
        &mut self,
        project: &str,
        validation_op: &'static str,
    ) -> Result<Vec<Encryption>, Box<Error>> {
        let raw = self
            .regional(
                ENCRYPTIONS,
                validation_op,
                ENCRYPTIONS_ROUTE,
                &[project],
                &[],
            )
            .await?;
        let rows = decode_encryptions(validation_op, &raw)?;
        self.rows(rows.len())?;
        self.retain_operands(ENCRYPTIONS, &rows)?;
        Ok(rows)
    }

    pub(crate) async fn encryptions_source(
        &mut self,
        project: &str,
        validation_op: &'static str,
        sources: &SourceSet,
    ) -> Result<Guarded<Vec<Encryption>>, Box<Error>> {
        self.guard_source(
            super::Request {
                operation: ENCRYPTIONS,
                template: ENCRYPTIONS_ROUTE,
                product: super::Product::Regional,
                path: &[project],
                query: &[],
                body: None,
            },
            validation_op,
            sources,
            |raw| {
                let rows = decode_encryptions(validation_op, &super::value(validation_op, raw)?)?;
                let count = rows.len();
                Ok((rows, count))
            },
        )
        .await
    }
}

#[derive(Default)]
struct DiskCatalog {
    indexes: HashMap<String, usize>,
    rows: Vec<VolumeType>,
}

impl DiskCatalog {
    fn extend(&mut self, types: impl IntoIterator<Item = VolumeType>) -> Result<(), Box<Error>> {
        for row in types {
            if let Some(&index) = self.indexes.get(row.quote_id()) {
                if self.rows.get(index) != Some(&row) {
                    return Err(invalid(TYPES, 200));
                }
            } else {
                self.indexes
                    .insert(row.quote_id().to_owned(), self.rows.len());
                self.rows.push(row);
            }
        }
        Ok(())
    }
}

fn decode_volume_types(
    validation_op: &'static str,
    raw: &Value,
    parent: &str,
    details: bool,
) -> Result<Vec<VolumeType>, Box<Error>> {
    let rows: Vec<VolumeType> = array(
        validation_op,
        raw,
        Some("volumeTypes"),
        &[
            "id",
            "volumeTypeId",
            "name",
            "iops",
            "minSize",
            "maxSize",
            "throughPut",
            "zoneId",
            "volumeTypeZoneId",
        ],
    )?;
    unique(
        validation_op,
        rows.iter().map(VolumeType::quote_id),
        PathIds::Strict,
    )?;
    if rows.iter().any(|row| {
        row.min_size <= 0
            || row.max_size < row.min_size
            || (!row.volume_type_zone_id.is_empty() && row.volume_type_zone_id != parent)
            || (details && (row.name.is_empty() || row.iops < 0))
    }) {
        return Err(invalid(validation_op, 200));
    }
    Ok(rows)
}

fn decode_encryptions(
    validation_op: &'static str,
    raw: &Value,
) -> Result<Vec<Encryption>, Box<Error>> {
    let rows: Vec<Encryption> = array(
        validation_op,
        raw,
        None,
        &["id", "name", "value", "displayKey", "key", "description"],
    )?;
    unique(
        validation_op,
        rows.iter().map(|row| row.key.as_str()),
        PathIds::WithUnderscore,
    )?;
    if rows
        .iter()
        .any(|row| matches!(row.key.as_str(), "none" | "all"))
    {
        return Err(invalid(validation_op, 200));
    }
    Ok(rows)
}

catalogue_operands!(ParentZone {
    uuid: true,
    is_enabled: false
});
catalogue_operands!(VolumeParent {
    id: true,
    zone: false
});
catalogue_operands!(VolumeType {
    id: true,
    volume_type_id: true,
    iops: false,
    min_size: false,
    max_size: false,
    throughput: false,
    zone_id: true,
    volume_type_zone_id: true
});
catalogue_operands!(Encryption { key: true });
