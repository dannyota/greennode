use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use serde::{Serialize, ser::SerializeStruct};
use serde_json::value::RawValue;
use zeroize::Zeroizing;

use super::wire::{Envelope, Read, error, go_marshal_reflects, invalid_input_with_evidence};
use super::{Client, Project, Region, S3Key};
use crate::go_text::go_upper;
use crate::model::wire::{Field, WireField};
use crate::output_number::{self, Style};
use crate::quote::catalog::{StorageRegion, storage_region_name};
use crate::wire::product::{
    evidence::Evidence,
    guard::{CachedValue, Guarded},
    identifier,
    options::PathIds,
};
use crate::wire::strict_json::{
    FieldNames, Shape, ShapeFailure, ShapeField, response_shape, validate_canonical_shape,
};
use crate::{Error, Failure, List, RequestContext, Secret, WriteDispatch};

const REGIONS: Read = Read::get("storage.ListRegions", "internal/v1/regions");
const PROJECTS: Read = Read::get("storage.ListProjects", "internal/v1/projects");
const KEYS: Read = Read {
    sensitive: true,
    ..Read::get("storage.ListS3Keys", "internal/v1/users/s3_keys")
};

/// Input for reading the account's vStorage regions.
#[derive(Clone, Copy, Default)]
pub struct ListRegionsInput {}

crate::error::debug_record!(ListRegionsInput {});

/// The account's vStorage regions.
pub type ListRegionsOutput = List<Region>;

/// Input for reading projects in one vStorage region.
#[derive(Clone, Default)]
pub struct ListProjectsInput {
    /// A catalog name or ID. Empty uses the configured region's default.
    pub region: String,
}

crate::error::debug_record!(ListProjectsInput { region });

/// The vStorage projects in a region.
pub type ListProjectsOutput = List<Project>;

/// Input for reading a project's S3 key metadata.
#[derive(Clone)]
pub struct ListS3KeysInput {
    /// A catalog name or ID. Empty uses the configured region's default.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
}

crate::error::debug_record!(ListS3KeysInput { region, project_id });

impl ListS3KeysInput {
    /// Selects a project in the configured region by default.
    pub fn new(project_id: impl Into<String>) -> Self {
        Self {
            region: String::new(),
            project_id: project_id.into(),
        }
    }
}

/// The project's S3 keys without secret material.
pub type ListS3KeysOutput = List<S3Key>;

#[expect(
    clippy::result_large_err,
    reason = "SDK failures retain typed errors and partial output"
)]
impl Client {
    /// Lists the vStorage regions and their endpoints.
    pub async fn list_regions(
        &self,
        ctx: &RequestContext,
        _: ListRegionsInput,
    ) -> Result<ListRegionsOutput, Failure<ListRegionsOutput>> {
        crate::wire::product::exit::finish!("storage.ListRegions", async {
            let mut evidence = Evidence::new();
            REGIONS
                .send(self, ctx, None, &[], &mut evidence, |found, evidence| {
                    found.require_success(REGIONS.id, evidence)?;
                    list(
                        &found,
                        REGIONS.id,
                        evidence,
                        &REGION_FIELDS,
                        |row: &mut Region| {
                            redact_id(&mut row.id, evidence)
                                && !integer_reflects(row.status, false, evidence)
                        },
                    )
                })
                .await
                .map_err(|error| read_failure(*error))
        })
    }

    /// Lists projects in the selected vStorage region.
    pub async fn list_projects(
        &self,
        ctx: &RequestContext,
        input: ListProjectsInput,
    ) -> Result<ListProjectsOutput, Failure<ListProjectsOutput>> {
        crate::wire::product::exit::finish!("storage.ListProjects", async {
            let mut evidence = Evidence::new();
            let region = self
                .resolve_region(ctx, PROJECTS.id, &input.region, &mut evidence)
                .await
                .map_err(|error| read_failure(*error))?;
            PROJECTS
                .send(
                    self,
                    ctx,
                    Some(&region.region_id),
                    &[],
                    &mut evidence,
                    |found, evidence| {
                        found.require_success(PROJECTS.id, evidence)?;
                        list(
                            &found,
                            PROJECTS.id,
                            evidence,
                            &PROJECT_FIELDS,
                            |row: &mut Project| screen_project(row, evidence),
                        )
                    },
                )
                .await
                .map_err(|error| read_failure(*error))
        })
    }

    /// Lists a vStorage project's S3 keys without exposing secrets.
    pub async fn list_s3_keys(
        &self,
        ctx: &RequestContext,
        input: ListS3KeysInput,
    ) -> Result<ListS3KeysOutput, Failure<ListS3KeysOutput>> {
        crate::wire::product::exit::finish!("storage.ListS3Keys", async {
            self.read_s3_keys(ctx, input)
                .await
                .map_err(|error| read_failure(*error))
        })
    }

    async fn read_s3_keys(
        &self,
        ctx: &RequestContext,
        input: ListS3KeysInput,
    ) -> Result<ListS3KeysOutput, Box<Error>> {
        let mut evidence = Evidence::new();
        evidence.absorb(self.session.configured_credentials());
        if input.project_id.is_empty() {
            return Err(invalid_input_with_evidence(
                "storage.ListS3Keys requires ProjectID",
                &evidence,
            ));
        }
        if !PathIds::Strict.allows(&input.project_id) {
            return Err(invalid_input_with_evidence(
                "storage.ListS3Keys requires ProjectID to match ^[A-Za-z0-9-]+$",
                &evidence,
            ));
        }
        if evidence.id_reflects(&input.project_id) {
            return Err(invalid_input_with_evidence(
                "storage.ListS3Keys requires ProjectID",
                &evidence,
            ));
        }
        let region = self
            .resolve_region(ctx, KEYS.id, &input.region, &mut evidence)
            .await?;
        KEYS.send(
            self,
            ctx,
            Some(&region.region_id),
            &[("projectId", &input.project_id)],
            &mut evidence,
            decode_keys,
        )
        .await
    }

    pub(super) async fn resolve_region(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        region: &str,
        evidence: &mut Evidence,
    ) -> Result<StorageRegion, Box<Error>> {
        evidence.absorb(self.session.configured_credentials());
        let name = storage_region_name(&self.configured_region, region).ok_or_else(|| {
            invalid_input_with_evidence(
                &format!("{op} requires Region: config region has no default vStorage region"),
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
            list_guard: Some(super::wire::ListGuard::Catalog(op)),
            ..REGIONS
        };
        let rows = request
            .send(self, ctx, None, &[], evidence, |found, evidence| {
                decode_region_list(found, op, evidence).map(Option::unwrap_or_default)
            })
            .await?;
        let regions = validate_region_catalogue(rows, op, evidence)?;
        if !region.is_empty() && evidence.id_reflects(region) {
            return Err(invalid_input_with_evidence(
                &format!("{op} requires Region"),
                evidence,
            ));
        }
        let selected = self.cache_selected_region(&name, regions, evidence)?;
        selected.ok_or_else(|| {
            invalid_input_with_evidence(&format!("{op}: unknown vStorage region"), evidence)
        })
    }
    pub(super) fn cached_region(
        &self,
        name: &str,
        evidence: &mut Evidence,
    ) -> Result<Option<StorageRegion>, Box<Error>> {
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
        proof.retain(evidence)?;
        Ok(Some(row.clone()))
    }

    pub(super) fn cache_selected_region(
        &self,
        name: &str,
        regions: ValidatedRegionRows,
        evidence: &Evidence,
    ) -> Result<Option<StorageRegion>, Box<Error>> {
        let mut rows = HashMap::new();
        for row in regions.0 {
            let id = go_upper(&row.region_id);
            let name = go_upper(&row.region_name);
            if name != id {
                rows.insert(name, row.clone());
            }
            rows.insert(id, row);
        }
        let Some(selected) = rows.get(name).cloned() else {
            return Ok(None);
        };
        let proof = Guarded::latest_direct((), evidence, REGIONS.id)?.into_cached_legacy()?;
        *self
            .regions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Arc::new(RegionCatalog::new(rows, proof)));
        Ok(Some(selected))
    }
}

pub(super) type RegionCatalog = CachedValue<HashMap<String, StorageRegion>>;

pub(crate) struct ValidatedRegionRows(Vec<StorageRegion>);

impl ValidatedRegionRows {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

pub(crate) fn decode_catalogue_regions(
    raw: &RawValue,
    evidence: &mut Evidence,
) -> Result<ValidatedRegionRows, Box<Error>> {
    let op = REGIONS.id;
    let envelope = Read {
        list_guard: Some(super::wire::ListGuard::Catalog(op)),
        ..REGIONS
    }
    .decode(raw.get(), evidence)?;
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
    evidence: &mut Evidence,
) -> Result<ValidatedRegionRows, Box<Error>> {
    evidence.keep_decoded_operands(REGIONS.id, &rows)?;
    evidence.recheck_read_proofs()?;
    let mut aliases = HashSet::new();
    let mut regions = Vec::with_capacity(rows.len());
    for row in rows {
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
        regions.push(StorageRegion {
            region_id: row.id,
            region_name: row.name,
        });
    }
    Ok(ValidatedRegionRows(regions))
}

fn decode_keys(found: Envelope, evidence: &mut Evidence) -> Result<ListS3KeysOutput, Box<Error>> {
    let invalid = |evidence: &Evidence| {
        error(
            KEYS.id,
            "InvalidResponse",
            "invalid key response; body withheld",
            evidence,
        )
    };
    let rows = found
        .list()
        .map(|raw| {
            let rows =
                serde_json::from_str::<Vec<&RawValue>>(raw.get()).map_err(|_| invalid(evidence))?;
            for row in rows {
                const SECRET: Shape<'static> = Shape::Object(&[ShapeField {
                    name: "secretKey",
                    shape: Shape::Any,
                }]);
                validate_canonical_shape(row.get().as_bytes(), &SECRET, row.get().len())
                    .map_err(|_| invalid(evidence))?;
                let value = serde_json::from_str::<Option<KeyMaterial>>(row.get())
                    .map_err(|_| invalid(evidence))?;
                if let Some(value) = value
                    .and_then(|row| row.secret_key)
                    .filter(|value| !value.is_empty())
                {
                    let value = Zeroizing::new(value);
                    evidence.add_received_redaction(&Secret::new(value.as_str()));
                    if crate::wire::product::exit::admission_exhausted() {
                        return Err(invalid(evidence));
                    }
                }
            }
            decode::<S3Key>(raw).map_err(|_| invalid(evidence))
        })
        .transpose()?;
    if !found.screen_key_metadata(evidence)
        || rows
            .as_ref()
            .is_some_and(|rows| rows.iter().any(|row| key_reflects(row, evidence)))
    {
        return Err(invalid(evidence));
    }
    found.require_success(KEYS.id, evidence)?;
    Ok(List {
        items: rows.unwrap_or_default(),
    })
}

const PROJECT_FIELDS: Shape<'static> = Shape::Array(&Shape::Object(&[
    ShapeField {
        name: "projectId",
        shape: Shape::Any,
    },
    ShapeField {
        name: "projectName",
        shape: Shape::Any,
    },
    ShapeField {
        name: "regionId",
        shape: Shape::Any,
    },
    ShapeField {
        name: "regionName",
        shape: Shape::Any,
    },
    ShapeField {
        name: "status",
        shape: Shape::Any,
    },
    ShapeField {
        name: "totalQuota",
        shape: Shape::Any,
    },
    ShapeField {
        name: "startTime",
        shape: Shape::Any,
    },
    ShapeField {
        name: "endTime",
        shape: Shape::Any,
    },
    ShapeField {
        name: "period",
        shape: Shape::Any,
    },
    ShapeField {
        name: "projectType",
        shape: Shape::Any,
    },
    ShapeField {
        name: "projectTypeName",
        shape: Shape::Any,
    },
    ShapeField {
        name: "purchaseTypeId",
        shape: Shape::Any,
    },
    ShapeField {
        name: "purchaseTypeName",
        shape: Shape::Any,
    },
    ShapeField {
        name: "enableAutoRenew",
        shape: Shape::Any,
    },
    ShapeField {
        name: "autoRenewPeriod",
        shape: Shape::Any,
    },
]));

const REGION_FIELDS: Shape<'static> = Shape::Array(&Shape::Object(&[
    ShapeField {
        name: "regionId",
        shape: Shape::Any,
    },
    ShapeField {
        name: "regionName",
        shape: Shape::Any,
    },
    ShapeField {
        name: "regionDisplayingName",
        shape: Shape::Any,
    },
    ShapeField {
        name: "description",
        shape: Shape::Any,
    },
    ShapeField {
        name: "backendType",
        shape: Shape::Any,
    },
    ShapeField {
        name: "s3Host",
        shape: Shape::Any,
    },
    ShapeField {
        name: "vosApiHost",
        shape: Shape::Any,
    },
    ShapeField {
        name: "accountUrl",
        shape: Shape::Any,
    },
    ShapeField {
        name: "authHost",
        shape: Shape::Any,
    },
    ShapeField {
        name: "status",
        shape: Shape::Any,
    },
]));

#[derive(serde::Deserialize)]
struct KeyMaterial {
    #[serde(rename = "secretKey")]
    secret_key: Option<String>,
}

pub(super) fn key_reflects(row: &S3Key, evidence: &Evidence) -> bool {
    [
        &row.user_key_id,
        &row.access_key,
        &row.project_id,
        &row.region_id,
        &row.user_id,
        &row.sub_user_id,
    ]
    .into_iter()
    .any(|id| evidence.id_reflects(id))
        || evidence.text_reflects(&row.created_date)
        || integer_reflects(row.status, false, evidence)
        || go_marshal_reflects(&KeyMetadata(row), evidence)
}

struct KeyMetadata<'a>(&'a S3Key);

impl Serialize for KeyMetadata<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let row = self.0;
        let mut output = serializer.serialize_struct("S3Key", 8)?;
        output.serialize_field("userKeyId", &identifier::checked(&row.user_key_id))?;
        output.serialize_field("accessKey", &identifier::checked(&row.access_key))?;
        output.serialize_field("projectId", &identifier::checked(&row.project_id))?;
        output.serialize_field("regionId", &identifier::checked(&row.region_id))?;
        output.serialize_field("userId", &identifier::checked(&row.user_id))?;
        output.serialize_field("subUserId", &identifier::checked(&row.sub_user_id))?;
        output.serialize_field("createdDate", &row.created_date)?;
        output.serialize_field("status", &row.status)?;
        output.end()
    }
}

fn redact_id(id: &mut String, evidence: &Evidence) -> bool {
    if evidence.id_reflects(id) {
        *id = "<redacted>".into();
    }
    !evidence.id_reflects(id)
}

fn screen_project(row: &mut Project, evidence: &Evidence) -> bool {
    redact_id(&mut row.id, evidence)
        && redact_id(&mut row.region_id, evidence)
        && ![row.project_type, row.purchase_type_id]
            .into_iter()
            .any(|value| integer_reflects(value, true, evidence))
        && ![Some(row.status), Some(row.period), row.auto_renew_period]
            .into_iter()
            .flatten()
            .any(|value| integer_reflects(value, false, evidence))
        && !rendered_number_reflects(row.total_quota, false, evidence)
        && !evidence.text_reflects(match row.enable_auto_renew {
            Some(true) => "true",
            Some(false) => "false",
            None => "null",
        })
        && (row.auto_renew_period.is_some() || !evidence.text_reflects("null"))
}

fn integer_reflects(value: i64, id: bool, evidence: &Evidence) -> bool {
    reflects(&value.to_string(), id, evidence)
        || rendered_number_reflects(value as f64, id, evidence)
}

fn rendered_number_reflects(value: f64, id: bool, evidence: &Evidence) -> bool {
    [Style::Json, Style::Fixed, Style::Key]
        .into_iter()
        .any(|style| {
            output_number::f64(value, style).is_none_or(|text| reflects(&text, id, evidence))
        })
}

fn reflects(text: &str, id: bool, evidence: &Evidence) -> bool {
    if id {
        evidence.id_reflects(text)
    } else {
        evidence.text_reflects(text)
    }
}

fn list<T: WireField>(
    envelope: &Envelope,
    op: &'static str,
    evidence: &Evidence,
    shape: &Shape<'_>,
    screen: impl Fn(&mut T) -> bool,
) -> Result<List<T>, Box<Error>> {
    let Some(raw) = envelope.list() else {
        return Ok(List { items: Vec::new() });
    };
    let mut items: Vec<T> = decode_list(raw, shape, FieldNames::Compatible, op, evidence)?;
    if !items
        .iter_mut()
        .all(|item| screen(item) && item.redact(evidence))
    {
        return Err(invalid_list(op, evidence));
    }
    Ok(List { items })
}

pub(super) fn decode_list<T: WireField>(
    raw: &RawValue,
    shape: &Shape<'_>,
    names: FieldNames,
    op: &'static str,
    evidence: &Evidence,
) -> Result<Vec<T>, Box<Error>> {
    let type_error = || error(op, "", "", evidence);
    match response_shape(raw, shape, names) {
        Ok(()) => decode(raw).map_err(|_| type_error()),
        Err(ShapeFailure::Type) => Err(type_error()),
        Err(ShapeFailure::Field) => Err(invalid_list(op, evidence)),
    }
}

fn invalid_list(op: &'static str, evidence: &Evidence) -> Box<Error> {
    error(
        op,
        "InvalidResponse",
        "invalid list response; body withheld",
        evidence,
    )
}

fn decode<T: WireField>(raw: &RawValue) -> serde_json::Result<Vec<T>> {
    serde_json::from_str::<Vec<Field<T>>>(raw.get())
        .map(|items| items.into_iter().map(|item| item.0).collect())
}

pub(super) fn read_failure<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotAWrite)
}
