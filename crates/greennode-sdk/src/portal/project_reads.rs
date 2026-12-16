use super::*;
use crate::wire::product::operation::Output;
use crate::wire::strict_json::{Shape, ShapeField, field_matches};
use serde::{Deserialize, Deserializer, de};

/// Selects all project zones.
#[derive(Clone, Default)]
pub struct ListZonesInput {}

crate::error::debug_record!(ListZonesInput {});
/// Selects all project quota entries.
#[derive(Clone, Default)]
pub struct ListQuotaUsedInput {}

crate::error::debug_record!(ListQuotaUsedInput {});
/// Selects a project quota by name.
#[derive(Clone, Default)]
pub struct GetQuotaInput {
    /// Quota name, matched with Go's simple case folding.
    pub name: String,
}

crate::error::debug_record!(GetQuotaInput { name });
/// Selects the project tag quota.
#[derive(Clone, Default)]
pub struct GetTagQuotaInput {}

crate::error::debug_record!(GetTagQuotaInput {});
/// Zone properties returned by the service.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all(serialize = "PascalCase", deserialize = "camelCase"))]
pub struct Zone {
    /// Zone identifier.
    #[serde(rename(serialize = "ID"))]
    pub id: Option<String>,
    /// Zone UUID.
    #[serde(rename(serialize = "UUID"))]
    pub uuid: Option<String>,
    /// Zone name.
    #[serde(default, deserialize_with = "null_string")]
    pub name: String,
    /// Zone type.
    pub zone_type: Option<String>,
    /// Whether this zone is the default.
    pub is_default: Option<bool>,
    /// Zone description.
    pub description: Option<String>,
    /// Whether this zone is enabled.
    pub is_enabled: Option<bool>,
    /// Volume count.
    pub volume_count: Option<i64>,
    /// Server count.
    pub server_count: Option<i64>,
    /// OpenStack zone.
    #[serde(rename(deserialize = "openstackZone"))]
    pub open_stack_zone: Option<String>,
    /// IP ranges.
    #[serde(rename(serialize = "IPRanges"))]
    pub ip_ranges: Option<Vec<String>>,
}

crate::wire::product::output::public_fields!(Zone {
    id,
    uuid,
    name,
    zone_type,
    is_default,
    description,
    is_enabled,
    volume_count,
    server_count,
    open_stack_zone,
    ip_ranges
});
/// A project quota with API-defined fields.
pub type Quota = UserInfo;
/// A project tag quota with API-defined fields.
pub type TagQuota = UserInfo;
/// Zones visible to the configured project.
pub type ListZonesOutput = crate::List<Zone>;
/// Quota entries for the configured project.
pub type ListQuotaUsedOutput = crate::List<Quota>;
/// One matching quota entry.
#[derive(Clone, PartialEq, Serialize)]
pub struct GetQuotaOutput {
    /// The matching quota.
    #[serde(rename = "Quota")]
    pub quota: Quota,
}

crate::wire::product::output::public_fields!(GetQuotaOutput { quota });
/// The project tag quota.
#[derive(Clone, PartialEq, Serialize)]
pub struct GetTagQuotaOutput {
    /// The tag quota.
    #[serde(rename = "TagQuota")]
    pub tag_quota: TagQuota,
}

crate::wire::product::output::public_fields!(GetTagQuotaOutput { tag_quota });

fn null_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

const LIST_KEYS: &[&str] = &[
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
];

#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct Collection<T>(Vec<T>);
impl<T> Default for Collection<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<'de, T: Deserialize<'de> + RetainedRow> Deserialize<'de> for Collection<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = <&serde_json::value::RawValue>::deserialize(deserializer)?;
        let text = raw.get();
        super::envelope::validate_wire_depth(text, super::envelope::MAX_WIRE_CONTAINERS)
            .map_err(de::Error::custom)?;
        if text.trim_start().starts_with('[') {
            validate_rows::<T>(text).map_err(de::Error::custom)?;
            return serde_json::from_str(text)
                .map(Self)
                .map_err(de::Error::custom);
        }
        let fields: BTreeMap<String, &serde_json::value::RawValue> =
            serde_json::from_str(text).map_err(de::Error::custom)?;
        let groups: &[&[&str]] = &[
            &["page"],
            &["pageSize", "size"],
            &["totalPage", "totalPages"],
            &["totalItem", "totalItems", "total"],
        ];
        for group in groups {
            let mut seen = None;
            let mut names = std::collections::HashSet::new();
            for (key, raw) in &fields {
                if let Some(name) = group.iter().find(|name| field_matches(key, name)) {
                    if !names.insert(*name) {
                        return Err(de::Error::custom("invalid portal metadata"));
                    }
                    let value: i64 = serde_json::from_str(raw.get()).map_err(de::Error::custom)?;
                    if value < 0 || seen.is_some_and(|old| old != value) {
                        return Err(de::Error::custom("invalid portal metadata"));
                    }
                    seen = Some(value);
                }
            }
        }
        let mut selected = None;
        for (key, value) in fields {
            if let Some(name) = LIST_KEYS.iter().find(|name| field_matches(&key, name))
                && (key != *name || selected.replace(value).is_some())
            {
                return Err(de::Error::custom("invalid portal list"));
            }
        }
        let raw = selected.ok_or_else(|| de::Error::custom("invalid portal list"))?;
        if !raw.get().trim_start().starts_with('[') {
            return Err(de::Error::custom("invalid portal list"));
        }
        validate_rows::<T>(raw.get()).map_err(de::Error::custom)?;
        serde_json::from_str(raw.get())
            .map(Self)
            .map_err(de::Error::custom)
    }
}

fn validate_rows<T: RetainedRow>(text: &str) -> Result<(), &'static str> {
    crate::wire::strict_json::validate_shape(text.as_bytes(), &Shape::Array(&T::SCHEMA), text.len())
        .map_err(|_| "invalid portal list rows")
}

trait RetainedRow: Serialize {
    const SCHEMA: Shape<'static>;
    fn reflects(&self, evidence: &crate::wire::product::evidence::Evidence) -> bool;
}

impl RetainedRow for Zone {
    const SCHEMA: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "id",
            shape: Shape::Any,
        },
        ShapeField {
            name: "uuid",
            shape: Shape::Any,
        },
        ShapeField {
            name: "name",
            shape: Shape::Any,
        },
        ShapeField {
            name: "zoneType",
            shape: Shape::Any,
        },
        ShapeField {
            name: "isDefault",
            shape: Shape::Any,
        },
        ShapeField {
            name: "description",
            shape: Shape::Any,
        },
        ShapeField {
            name: "isEnabled",
            shape: Shape::Any,
        },
        ShapeField {
            name: "volumeCount",
            shape: Shape::Any,
        },
        ShapeField {
            name: "serverCount",
            shape: Shape::Any,
        },
        ShapeField {
            name: "openstackZone",
            shape: Shape::Any,
        },
        ShapeField {
            name: "ipRanges",
            shape: Shape::Any,
        },
    ]);

    fn reflects(&self, evidence: &crate::wire::product::evidence::Evidence) -> bool {
        evidence.serialized_output_reflects(self)
    }
}

impl RetainedRow for QuotaRow {
    const SCHEMA: Shape<'static> = Shape::Any;

    fn reflects(&self, evidence: &crate::wire::product::evidence::Evidence) -> bool {
        evidence.serialized_output_reflects(&super::value::unredacted_fields(&self.0.fields))
    }
}

impl<T: for<'de> Deserialize<'de> + RetainedRow> Output for Collection<T> {
    const SCHEMA: Shape<'static> = Shape::Any;

    fn reflected_response(
        operation: &Operation,
        response: &crate::wire::product::sender::Response,
    ) -> Box<Error> {
        Box::new(super::envelope::invalid_response(operation, response))
    }

    fn decode_response(
        operation: &Operation,
        response: &crate::wire::product::sender::Response,
    ) -> Result<Self, Box<Error>> {
        if response.status != StatusCode::OK
            || (!response.empty_body() && response.malformed_json())
        {
            return operation::decode_response(operation, response);
        }
        let invalid = || Self::reflected_response(operation, response);
        let output: Self =
            operation::decode_response(operation, response).map_err(|_| invalid())?;
        let evidence =
            crate::wire::product::evidence::Evidence::from_credentials(&response.credentials);
        if output.0.iter().any(|row| row.reflects(&evidence)) {
            return Err(invalid());
        }
        Ok(output)
    }
}

#[derive(Serialize)]
#[serde(transparent)]
struct QuotaRow(UserInfo);

impl<'de> Deserialize<'de> for QuotaRow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = UserInfo::deserialize(deserializer)?;
        for field in value.fields.values_mut() {
            normalize_numbers(field).map_err(de::Error::custom)?;
        }
        Ok(Self(value))
    }
}

fn normalize_numbers(value: &mut PortalValue) -> Result<(), &'static str> {
    let mut stack = vec![value];
    while let Some(current) = stack.pop() {
        match current {
            PortalValue::Number(number) => {
                let float = number.as_f64().ok_or("invalid number")?;
                let text = crate::output_number::f64(float, crate::output_number::Style::Json)
                    .ok_or("invalid number")?;
                *number = PortalNumber::from_normalized(text)?;
            }
            PortalValue::Array(values) => {
                stack.extend(values.iter_mut());
            }
            PortalValue::Object(fields) => {
                stack.extend(fields.values_mut());
            }
            PortalValue::Null | PortalValue::Bool(_) | PortalValue::String(_) => {}
        }
    }
    Ok(())
}

impl<'de> Deserialize<'de> for UserInfo {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = <&serde_json::value::RawValue>::deserialize(deserializer)?;
        if crate::go_json::has_reserved_key(raw.get().as_bytes()) {
            return Err(de::Error::custom("invalid portal object"));
        }
        Ok(Self {
            fields: super::envelope::decode_object(raw).map_err(de::Error::custom)?,
        })
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Reads zones for the configured project.
    pub async fn list_zones(
        &self,
        ctx: &RequestContext,
        _: ListZonesInput,
    ) -> Result<ListZonesOutput, Failure<ListZonesOutput>> {
        crate::wire::product::exit::finish!("portal.ListZones", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let items = self
                .project_read::<Collection<Zone>, _>(ctx, "portal.ListZones", "v1/{}/zones")
                .await?
                .0;
            Ok(crate::List { items })
        })
    }
    /// Reads quota entries for the configured project.
    pub async fn list_quota_used(
        &self,
        ctx: &RequestContext,
        _: ListQuotaUsedInput,
    ) -> Result<ListQuotaUsedOutput, Failure<ListQuotaUsedOutput>> {
        crate::wire::product::exit::finish!("portal.ListQuotaUsed", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let items = self
                .project_read::<Collection<QuotaRow>, _>(
                    ctx,
                    "portal.ListQuotaUsed",
                    "v2/{}/quotas/quotaUsed",
                )
                .await?
                .0;
            Ok(crate::List {
                items: items.into_iter().map(|row| row.0).collect(),
            })
        })
    }
    /// Finds the first quota entry matching the supplied name.
    pub async fn get_quota(
        &self,
        ctx: &RequestContext,
        input: GetQuotaInput,
    ) -> Result<GetQuotaOutput, Failure<GetQuotaOutput>> {
        crate::wire::product::exit::finish!("portal.GetQuota", async {
            crate::wire::product::exit::record_origins!(self.session, input, GetQuotaInput; name);
            if input.name.is_empty() {
                return Err(Failure::new(
                    Error::new(ErrorClass::InvalidInput),
                    None,
                    WriteDispatch::NotAWrite,
                ));
            }
            let list = self
                .list_quota_used(ctx, ListQuotaUsedInput {})
                .await
                .map_err(|e| Failure::new(e.into_parts().0, None, WriteDispatch::NotAWrite))?;
            let quota = list.items.into_iter().find(|quota| {
                [
                    "name",
                    "quotaName",
                    "resourceName",
                    "resource",
                    "key",
                    "type",
                ]
                .iter()
                .any(|key| {
                    quota
                        .fields
                        .get(*key)
                        .is_some_and(|value| match value.as_str() {
                            Some(text) => crate::go_text::go_equal_fold(text, &input.name),
                            None => super::go_value::sprint(value).is_some_and(|text| {
                                crate::go_text::go_equal_fold(&text, &input.name)
                            }),
                        })
                })
            });
            quota.map(|quota| GetQuotaOutput { quota }).ok_or_else(|| {
                Failure::new(
                    Error::new(ErrorClass::NotFound).with_detail(crate::Diagnostic::QuotaNotFound),
                    None,
                    WriteDispatch::NotAWrite,
                )
            })
        })
    }
    /// Reads the project tag quota.
    pub async fn get_tag_quota(
        &self,
        ctx: &RequestContext,
        _: GetTagQuotaInput,
    ) -> Result<GetTagQuotaOutput, Failure<GetTagQuotaOutput>> {
        crate::wire::product::exit::finish!("portal.GetTagQuota", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let envelope = self
                .project_read::<Envelope, _>(ctx, "portal.GetTagQuota", "v2/{}/tag/quota")
                .await?;
            Ok(GetTagQuotaOutput {
                tag_quota: envelope.0,
            })
        })
    }
    async fn project_read<T: Output, O>(
        &self,
        ctx: &RequestContext,
        id: &'static str,
        template: &'static str,
    ) -> Result<T, Failure<O>> {
        self.project_read_with_evidence(ctx, id, template, &mut Evidence::new())
            .await
    }

    pub(super) async fn project_read_with_evidence<T: Output, O>(
        &self,
        ctx: &RequestContext,
        id: &'static str,
        template: &'static str,
        evidence: &mut Evidence,
    ) -> Result<T, Failure<O>> {
        let failure = |error| Failure::new(error, None, WriteDispatch::NotAWrite);
        let project = self
            .session
            .require_project_id(ctx)
            .await
            .map_err(|e| failure(*e))?;
        let base = self
            .session
            .endpoints()
            .vserver
            .as_ref()
            .ok_or_else(|| failure(Error::new(ErrorClass::InvalidConfig)))?;
        let mut operation = user_info_operation();
        operation.id = id;
        operation.template = template;
        let deadline = self.session.clock().monotonic_now() + Duration::from_secs(30);
        let ctx = ctx.child_with_deadline(deadline);
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(&ctx, &mut jitter)
            .map_err(|e| failure(*e))?;
        let empty = SourceSet::default();
        let options = Options::with_sources(&empty);
        operation::execute_with_evidence::<T>(
            runtime,
            base,
            &operation,
            &options,
            &[&project],
            &[],
            self.session.bearer_source(),
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .map(|(_, output)| output)
        .map_err(|error| failure(withheld(&operation, error.into_parts().0)))
    }
}
