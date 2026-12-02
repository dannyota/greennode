use serde::Serialize;
use serde_json::value::RawValue;

use crate::model::wire::{Field, WireField};
use crate::wire::product::{evidence::Evidence, options::PathIds, response};
use crate::{ApiError, Error, PagedList};

use super::NatInstance;
use super::inventory::screen;
use super::nat_catalog::{INSTANCES, ListNatInstancesOutput};
use super::wire::{Fields, Read};

pub(super) fn catalog_invalid(read: Read, evidence: &Evidence) -> Error {
    read.invalid_as(evidence, "NAT response had invalid structure")
}

pub(super) fn catalog_data<'a>(
    text: &'a str,
    expected_code: i64,
    evidence: &Evidence,
) -> Result<&'a RawValue, ()> {
    if reflects(text, evidence) {
        return Err(());
    }
    let fields = Fields::decode(text)?;
    let code: &RawValue = fields.required("code")?;
    if !fields.required::<bool>("success")? || !numeric_code(code.get(), expected_code) {
        return Err(());
    }
    fields
        .raw("data")?
        .filter(|raw| raw.get() != "null")
        .ok_or(())
}

pub(super) fn numeric_code(raw: &str, expected: i64) -> bool {
    if raw.len() > 128 || !matches!(raw.as_bytes().first(), Some(b'-' | b'0'..=b'9')) {
        return false;
    }
    let (mantissa, exponent) = raw.split_once(['e', 'E']).unwrap_or((raw, "0"));
    let fraction = mantissa
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len());
    let mut digits = mantissa.replace('.', "");
    if expected == 0 {
        return digits
            .trim_start_matches('-')
            .bytes()
            .all(|byte| byte == b'0');
    }
    if digits.starts_with('-') {
        return false;
    }
    let significant = digits.trim_end_matches('0').len();
    let zeros = digits.len() - significant;
    digits.truncate(significant);
    digits.trim_start_matches('0') == "2"
        && exponent.parse::<i64>().is_ok_and(|exp| {
            exp == 2 + i64::try_from(fraction).unwrap_or_default()
                - i64::try_from(zeros).unwrap_or_default()
        })
}

pub(super) fn decode_rows<T: WireField + Serialize>(
    raw: &RawValue,
    required: &[&str],
    validate: impl Fn(&Fields<'_>, &T) -> Result<(), ()>,
    evidence: &Evidence,
) -> Result<Vec<T>, ()> {
    let raw_rows: Vec<&RawValue> = serde_json::from_str(raw.get()).map_err(|_| ())?;
    raw_rows
        .into_iter()
        .map(|raw| {
            let fields: Fields<'_> = serde_json::from_str(raw.get()).map_err(|_| ())?;
            require_nonnull(&fields, required)?;
            let mut row: T = serde_json::from_str(raw.get()).map_err(|_| ())?;
            validate(&fields, &row)?;
            if reflects(&serde_json::to_string(&row).map_err(|_| ())?, evidence)
                || !row.redact(evidence)
            {
                return Err(());
            }
            Ok(row)
        })
        .collect()
}

pub(super) fn require_nonnull(fields: &Fields<'_>, names: &[&str]) -> Result<(), ()> {
    for name in names {
        if fields.raw(name)?.is_none_or(|raw| raw.get() == "null") {
            return Err(());
        }
    }
    Ok(())
}

pub(super) fn check_nulls(fields: &Fields<'_>, names: &[&str]) -> Result<(), ()> {
    for name in names {
        if fields.raw(name)?.is_some_and(|raw| raw.get() == "null") {
            return Err(());
        }
    }
    Ok(())
}

fn check_null_elements(fields: &Fields<'_>, name: &str) -> Result<(), ()> {
    let Some(raw) = fields.raw(name)? else {
        return Ok(());
    };
    match serde_json::from_str::<Vec<Option<serde::de::IgnoredAny>>>(raw.get()) {
        Ok(items) if items.iter().any(Option::is_none) => Err(()),
        _ => Ok(()),
    }
}

pub(super) fn reflects(text: &str, evidence: &Evidence) -> bool {
    !evidence.peer_body_screen(text.as_bytes()).is_clean()
        || response::reflects_credential_forms(text, evidence.credentials())
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(super) fn decode_instances(
    text: &str,
    evidence: &Evidence,
) -> Result<ListNatInstancesOutput, Error> {
    decode_instances_with_policy(text, evidence, false)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(super) fn decode_guard_instances(
    text: &str,
    evidence: &Evidence,
) -> Result<ListNatInstancesOutput, Error> {
    decode_instances_with_policy(text, evidence, true)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn decode_instances_with_policy(
    text: &str,
    evidence: &Evidence,
    guard: bool,
) -> Result<ListNatInstancesOutput, Error> {
    let invalid = |message| INSTANCES.invalid_as(evidence, message);
    if reflects(text, evidence) {
        return Err(invalid("invalid list envelope"));
    }
    let fields = Fields::decode(text).map_err(|()| invalid("invalid list envelope"))?;
    let success = fields
        .optional::<Option<bool>>("success")
        .map_err(|()| invalid("invalid list envelope"))?
        .flatten();
    let code = if guard {
        fields
            .raw("code")
            .map_err(|()| invalid("invalid list envelope"))?;
        String::new()
    } else {
        fields
            .optional::<Field<String>>("code")
            .map_err(|()| invalid("invalid list envelope"))?
            .map_or_else(String::new, |field| field.0)
    };
    let message = fields
        .optional::<Field<String>>("message")
        .map_err(|()| invalid("invalid list envelope"))?
        .map_or_else(String::new, |field| field.0);
    match success {
        None => return Err(invalid("missing success")),
        Some(false) => {
            return Err(screen(
                Error::from_api(ApiError::without_fallback(
                    INSTANCES.id,
                    Some(200),
                    response::sanitize_error_text(&code, evidence.credentials()),
                    response::sanitize_error_text(&message, evidence.credentials()),
                    false,
                )),
                evidence,
            ));
        }
        Some(true) => (),
    }
    let count = |name, minimum| -> Result<i64, Error> {
        fields
            .optional::<Field<Option<i64>>>(name)
            .map_err(|()| invalid("invalid list envelope"))?
            .and_then(|field| field.0)
            .filter(|&value| value >= minimum && !evidence.text_reflects(&value.to_string()))
            .ok_or_else(|| invalid("invalid page metadata"))
    };
    let page = count("page", 1)?;
    let page_size = count("size", 1)?;
    let total_page = count("totalPage", 0)?;
    let total_item = count("total", 0)?;
    let items = match fields
        .raw("data")
        .map_err(|()| invalid("invalid list envelope"))?
    {
        None if total_page == 0 && total_item == 0 => Vec::new(),
        None => return Err(invalid("missing data for nonempty list")),
        Some(data) if data.get() == "null" => return Err(invalid("null data")),
        Some(data) => decode_rows(
            data,
            &[],
            |fields, _: &NatInstance| {
                if let Some(package) = fields.optional::<Fields<'_>>("natPackage")? {
                    check_nulls(
                        &package,
                        &[
                            "id",
                            "uuid",
                            "name",
                            "createdAt",
                            "packageId",
                            "default",
                            "image",
                        ],
                    )?;
                    if let Some(image) = package.optional::<Fields<'_>>("image")? {
                        check_nulls(
                            &image,
                            &[
                                "id",
                                "uuid",
                                "imageType",
                                "imageVersion",
                                "licence",
                                "flavorZoneIds",
                                "packageLimit",
                            ],
                        )?;
                        check_null_elements(&image, "flavorZoneIds")?;
                        if let Some(limit) = image.optional::<Fields<'_>>("packageLimit")? {
                            check_nulls(&limit, &["cpu", "memory", "diskSize"])?;
                        }
                    }
                }
                if let Some(vpc) = fields.optional::<Fields<'_>>("vpc")? {
                    check_nulls(
                        &vpc,
                        &[
                            "uuid",
                            "name",
                            "cidr",
                            "status",
                            "regionId",
                            "projectId",
                            "lastSyncTime",
                            "dnsStatus",
                        ],
                    )?;
                }
                check_nulls(
                    fields,
                    &[
                        "uuid",
                        "natName",
                        "status",
                        "createdAt",
                        "updatedAt",
                        "projectUuid",
                        "zoneUuid",
                        "natPackage",
                        "vpc",
                    ],
                )
            },
            evidence,
        )
        .map_err(|()| invalid("invalid NAT rows"))?,
    };
    for item in &items {
        if !PathIds::WithUnderscore.allows(&item.uuid) || evidence.id_reflects(&item.uuid) {
            return Err(invalid("missing NAT uuid"));
        }
        if nat_ids_reflect(item, evidence) {
            return Err(invalid("invalid NAT identifier"));
        }
    }
    Ok(PagedList {
        items,
        page,
        page_size,
        total_page,
        total_item,
    })
}

pub(super) fn nat_ids_reflect(item: &NatInstance, evidence: &Evidence) -> bool {
    let package = &item.nat_package;
    let image = &package.image;
    [
        &item.uuid,
        &item.project_uuid,
        &item.zone_uuid,
        &package.id,
        &package.uuid,
        &package.package_id,
        &image.id,
        &image.uuid,
        &item.vpc.uuid,
        &item.vpc.region_id,
        &item.vpc.project_id,
    ]
    .into_iter()
    .chain(&image.flavor_zone_ids)
    .any(|id| evidence.id_reflects(id))
}
