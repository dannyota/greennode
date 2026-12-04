mod inputs;
mod wire;
mod workflow;

pub use inputs::{
    CreateHostedZoneInput, CreateHostedZoneOutput, CreateRecordInput, CreateRecordOutput,
    DeleteHostedZoneInput, DeleteHostedZoneOutput, DeleteRecordInput, DeleteRecordOutput,
    UpdateHostedZoneInput, UpdateHostedZoneOutput, UpdateRecordInput, UpdateRecordOutput,
};
pub use workflow::ErrorDetail;

use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Serialize;

use super::{Client, Field, HostedZone, Record, RecordValue, api_error, validate_ids};
use crate::error::SafeText;
use crate::wire::product::guard::SourceSet;
use crate::{ApiError, Error, Failure, RequestContext, WriteDispatch};
use wire::{Acknowledgement, Detail, RecordValueBody};
use workflow::{
    ACTIVE, RECORD, RECORDS, RecordWait, Workflow, ZONE, ZONES, discard_partial, encode,
    failure_reason, invalid, not_sent,
};

const CREATE_ZONE: &str = "dns.CreateHostedZone";
const UPDATE_ZONE: &str = "dns.UpdateHostedZone";
const DELETE_ZONE: &str = "dns.DeleteHostedZone";
const CREATE_RECORD: &str = "dns.CreateRecord";
const UPDATE_RECORD: &str = "dns.UpdateRecord";
const DELETE_RECORD: &str = "dns.DeleteRecord";

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Creates a private zone. Unless `no_wait` is set, waits for it to become ACTIVE.
    pub async fn create_hosted_zone(
        &self,
        ctx: &RequestContext,
        input: CreateHostedZoneInput,
    ) -> Result<CreateHostedZoneOutput, Failure<CreateHostedZoneOutput>> {
        crate::wire::product::exit::finish!("dns.CreateHostedZone", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; domain_name, vpc_ids, description, no_wait);
            require(
                CREATE_ZONE,
                &[("DomainName", !input.domain_name.is_empty())],
            )?;
            let body = encode(&CreateZoneBody {
                domain_name: &input.domain_name,
                assoc_vpc_ids: &input.vpc_ids,
                zone_type: "PRIVATE",
                description: &input.description,
            })?;
            let mut flow = Workflow::start(self, ctx, CREATE_ZONE).await?;
            let (status, receipt) = flow
                .send::<crate::wire::product::guard::Acknowledgement<Detail<Option<HostedZone>>>>(
                    Method::POST,
                    ZONES,
                    &[],
                    body,
                    &SourceSet::default(),
                )
                .await
                .map_err(create_failure(CREATE_ZONE))?;
            let (Detail { data: Some(zone) }, acknowledged) = receipt
                .into_id(|response| {
                    response
                        .data
                        .as_ref()
                        .filter(|zone| !zone.id.is_empty())
                        .map(|zone| zone.id.as_str())
                })
                .map_err(|error| {
                    create_failure::<(), _>(CREATE_ZONE)(Failure::new(
                        *error,
                        None,
                        WriteDispatch::MayHaveBeenSent,
                    ))
                })?
                .ok_or_else(|| missing_id(CREATE_ZONE, status))?
            else {
                return Err(missing_id(CREATE_ZONE, status));
            };
            flow.with_acknowledgement(&acknowledged, async move |flow, id, sources| {
                if input.no_wait {
                    return Ok(CreateHostedZoneOutput {
                        hosted_zone: flow.clean(zone),
                    });
                }
                flow.settle_zone(
                    id,
                    zone,
                    false,
                    (sources, &SourceSet::default()),
                    |zone| zone.status == ACTIVE,
                    |hosted_zone| CreateHostedZoneOutput { hosted_zone },
                )
                .await
            })
            .await
        })
    }

    /// Reads a complete snapshot and sends one replacement. An uncertain write retains safe partial zone data.
    pub async fn update_hosted_zone(
        &self,
        ctx: &RequestContext,
        input: UpdateHostedZoneInput,
    ) -> Result<UpdateHostedZoneOutput, Failure<UpdateHostedZoneOutput>> {
        crate::wire::product::exit::finish!("dns.UpdateHostedZone", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; hosted_zone_id, vpc_ids, description, no_wait);
            let id = input.hosted_zone_id.as_str();
            validate_ids(UPDATE_ZONE, &[("HostedZoneID", id)]).map_err(|error| not_sent(*error))?;
            require_change(
                UPDATE_ZONE,
                input.description.is_some() || input.vpc_ids.is_some(),
            )?;
            let mut flow = Workflow::start(self, ctx, UPDATE_ZONE).await?;
            let (current, snapshot) = flow
                .ready(id)
                .await?
                .into_checked_parts(&flow.evidence)
                .map_err(|error| not_sent(*error))?;
            let sources = snapshot.sources().map_err(|error| not_sent(*error))?;
            if (input.description.is_none()
                && flow
                    .evidence
                    .credentials()
                    .reflects(current.description.as_bytes()))
                || (input.vpc_ids.is_none()
                    && current
                        .associated_vpc_ids
                        .iter()
                        .any(|vpc| flow.evidence.credentials().reflects(vpc.as_bytes())))
            {
                return Err(not_sent(api_error(
                    "",
                    "",
                    "dns.UpdateHostedZone: incomplete hosted zone replacement snapshot",
                )));
            }
            let uses_snapshot = input.description.is_none() || input.vpc_ids.is_none();
            let description = input.description.unwrap_or(current.description);
            let assoc_vpc_ids = input.vpc_ids.unwrap_or(current.associated_vpc_ids);
            let body = encode(&UpdateZoneBody {
                description: &description,
                assoc_vpc_ids: &assoc_vpc_ids,
            })?;
            let fallback = HostedZone {
                id: id.into(),
                description,
                associated_vpc_ids: assoc_vpc_ids,
                ..HostedZone::default()
            };
            if let Err(err) = flow
                .send::<Acknowledgement>(Method::PUT, ZONE, &[id], body, sources)
                .await
            {
                let (error, _, dispatch) = err.into_parts();
                if dispatch == WriteDispatch::NotSent || is_rejected(&error) {
                    return Err(Failure::new(error, None, dispatch));
                }
                let error = flow
                    .unconfirmed(&format!(
                        "replacement outcome is uncertain; read the zone before another write: {}",
                        failure_reason(&error)
                    ))
                    .with_cause(error);
                return Err(flow.after_write(error, || UpdateHostedZoneOutput {
                    hosted_zone: flow.clean(fallback),
                }));
            }
            let description = fallback.description.clone();
            let vpc_ids = fallback.associated_vpc_ids.clone();
            let empty = SourceSet::default();
            let goal = if uses_snapshot && !input.no_wait {
                sources.clone()
            } else {
                SourceSet::default()
            };
            drop(snapshot);
            flow.settle_zone(
                id,
                fallback,
                input.no_wait,
                (&empty, &goal),
                |zone| {
                    zone.status == ACTIVE
                        && zone.description == description
                        && same_vpcs(&zone.associated_vpc_ids, &vpc_ids)
                },
                |hosted_zone| UpdateHostedZoneOutput { hosted_zone },
            )
            .await
        })
    }

    /// Deletes one hosted zone. Unless `no_wait` is set, waits until the zone is no longer found.
    pub async fn delete_hosted_zone(
        &self,
        ctx: &RequestContext,
        input: DeleteHostedZoneInput,
    ) -> Result<DeleteHostedZoneOutput, Failure<DeleteHostedZoneOutput>> {
        crate::wire::product::exit::finish!("dns.DeleteHostedZone", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; hosted_zone_id, no_wait);
            let id = input.hosted_zone_id.as_str();
            validate_ids(DELETE_ZONE, &[("HostedZoneID", id)]).map_err(|error| not_sent(*error))?;
            let mut flow = Workflow::start(self, ctx, DELETE_ZONE).await?;
            let sources = flow.ready_sources(id).await?;
            flow.send::<Acknowledgement>(Method::DELETE, ZONE, &[id], Bytes::new(), &sources)
                .await
                .map_err(discard_partial)?;
            drop(sources);
            let output = DeleteHostedZoneOutput {};
            if input.no_wait {
                Ok(output)
            } else {
                flow.wait_gone(id, None, output).await
            }
        })
    }

    /// Creates one record in a ready zone. Unless `no_wait` is set, waits for both to become ACTIVE.
    pub async fn create_record(
        &self,
        ctx: &RequestContext,
        input: CreateRecordInput,
    ) -> Result<CreateRecordOutput, Failure<CreateRecordOutput>> {
        crate::wire::product::exit::finish!("dns.CreateRecord", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; hosted_zone_id, record_type, values, sub_domain, ttl, routing_policy, sticky_session, no_wait);
            let zone_id = input.hosted_zone_id.as_str();
            require(
                CREATE_RECORD,
                &[
                    ("HostedZoneID", !zone_id.is_empty()),
                    ("Type", !input.record_type.is_empty()),
                ],
            )?;
            validate_ids(CREATE_RECORD, &[("HostedZoneID", zone_id)])
                .map_err(|error| not_sent(*error))?;
            let values = record_values(&input.values)?;
            let body = encode(&RecordBody {
                sub_domain: Some(&input.sub_domain),
                ttl: Some(if input.ttl == 0 { 300 } else { input.ttl }),
                record_type: Some(&input.record_type),
                routing_policy: Some(if input.routing_policy.is_empty() {
                    "simple-routing"
                } else {
                    &input.routing_policy
                }),
                value: Some(values),
                enable_sticky_session: input.sticky_session,
            })?;
            let mut flow = Workflow::start(self, ctx, CREATE_RECORD).await?;
            let sources = flow.ready_sources(zone_id).await?;
            let (status, receipt) = flow
                .send::<crate::wire::product::guard::Acknowledgement<Detail<Option<Record>>>>(
                    Method::POST,
                    RECORDS,
                    &[zone_id],
                    body,
                    &sources,
                )
                .await
                .map_err(create_failure(CREATE_RECORD))?;
            drop(sources);
            let (Detail { data: Some(record) }, acknowledged) = receipt
                .into_id(|response| {
                    response
                        .data
                        .as_ref()
                        .filter(|record| !record.id.is_empty())
                        .map(|record| record.id.as_str())
                })
                .map_err(|error| {
                    create_failure::<(), _>(CREATE_RECORD)(Failure::new(
                        *error,
                        None,
                        WriteDispatch::MayHaveBeenSent,
                    ))
                })?
                .ok_or_else(|| missing_id(CREATE_RECORD, status))?
            else {
                return Err(missing_id(CREATE_RECORD, status));
            };
            flow.with_acknowledgement(&acknowledged, async move |flow, id, sources| {
                if input.no_wait {
                    return Ok(CreateRecordOutput {
                        record: flow.clean(record),
                    });
                }
                flow.settle_record(
                    (zone_id, id),
                    record,
                    RecordWait::Active,
                    sources,
                    |record, _| record.status == ACTIVE,
                    |record| CreateRecordOutput { record },
                )
                .await
            })
            .await
        })
    }

    /// Updates supplied fields once a zone is ready. With `no_wait`, reads the record once after the write.
    pub async fn update_record(
        &self,
        ctx: &RequestContext,
        input: UpdateRecordInput,
    ) -> Result<UpdateRecordOutput, Failure<UpdateRecordOutput>> {
        crate::wire::product::exit::finish!("dns.UpdateRecord", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; hosted_zone_id, record_id, sub_domain, record_type, ttl, routing_policy, values, sticky_session, no_wait);
            let path = (&*input.hosted_zone_id, &*input.record_id);
            validate_ids(
                UPDATE_RECORD,
                &[("HostedZoneID", path.0), ("RecordID", path.1)],
            )
            .map_err(|error| not_sent(*error))?;
            require_change(
                UPDATE_RECORD,
                input.sub_domain.is_some()
                    || input.record_type.is_some()
                    || input.ttl.is_some()
                    || input.routing_policy.is_some()
                    || input.values.is_some()
                    || input.sticky_session.is_some(),
            )?;
            let body = encode(&RecordBody {
                sub_domain: input.sub_domain.as_deref(),
                ttl: input.ttl,
                record_type: input.record_type.as_deref(),
                routing_policy: input.routing_policy.as_deref(),
                value: input.values.as_deref().map(record_values).transpose()?,
                enable_sticky_session: input.sticky_session,
            })?;
            let mut flow = Workflow::start(self, ctx, UPDATE_RECORD).await?;
            let sources = flow.ready_sources(path.0).await?;
            flow.send::<Acknowledgement>(Method::PUT, RECORD, &[path.0, path.1], body, &sources)
                .await
                .map_err(discard_partial)?;
            drop(sources);
            let fallback = Record {
                id: path.1.into(),
                hosted_zone_id: path.0.into(),
                sub_domain: input.sub_domain.clone().unwrap_or_default(),
                record_type: input.record_type.clone().unwrap_or_default(),
                ttl: Field::Value(input.ttl.unwrap_or_default()),
                routing_policy: input.routing_policy.clone().unwrap_or_default(),
                value: input.values.clone().unwrap_or_default(),
                enable_sticky_session: input.sticky_session.map(Field::Value),
                ..Record::default()
            };
            let wait = if input.no_wait {
                RecordWait::Once
            } else {
                RecordWait::AfterActive
            };
            flow.settle_record(
                path,
                fallback,
                wait,
                &SourceSet::default(),
                |record, zone| record.status == ACTIVE && matches_update(record, zone, &input),
                |record| UpdateRecordOutput { record },
            )
            .await
        })
    }

    /// Deletes one record in a ready zone. Unless `no_wait` is set, waits until the record is no longer found.
    pub async fn delete_record(
        &self,
        ctx: &RequestContext,
        input: DeleteRecordInput,
    ) -> Result<DeleteRecordOutput, Failure<DeleteRecordOutput>> {
        crate::wire::product::exit::finish!("dns.DeleteRecord", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; hosted_zone_id, record_id, no_wait);
            let path = (&*input.hosted_zone_id, &*input.record_id);
            validate_ids(
                DELETE_RECORD,
                &[("HostedZoneID", path.0), ("RecordID", path.1)],
            )
            .map_err(|error| not_sent(*error))?;
            let mut flow = Workflow::start(self, ctx, DELETE_RECORD).await?;
            let sources = flow.ready_sources(path.0).await?;
            flow.send::<Acknowledgement>(
                Method::DELETE,
                RECORD,
                &[path.0, path.1],
                Bytes::new(),
                &sources,
            )
            .await
            .map_err(discard_partial)?;
            drop(sources);
            let output = DeleteRecordOutput {};
            if input.no_wait {
                Ok(output)
            } else {
                flow.wait_gone(path.0, Some(path.1), output).await
            }
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateZoneBody<'a> {
    domain_name: &'a str,
    assoc_vpc_ids: &'a [String],
    #[serde(rename = "type")]
    zone_type: &'static str,
    description: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateZoneBody<'a> {
    assoc_vpc_ids: &'a [String],
    description: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    sub_domain: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl: Option<i64>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    record_type: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    routing_policy: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<Vec<RecordValueBody<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    enable_sticky_session: Option<bool>,
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
fn record_values<T>(values: &[RecordValue]) -> Result<Vec<RecordValueBody<'_>>, Failure<T>> {
    values
        .iter()
        .map(RecordValueBody::try_from)
        .collect::<Result<_, ()>>()
        .map_err(|()| {
            not_sent(invalid(
                "vngcloud: invalid input: Values contains a redacted weight",
            ))
        })
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
fn require<T>(operation: &str, fields: &[(&str, bool)]) -> Result<(), Failure<T>> {
    match fields.iter().find(|(_, present)| !present) {
        Some((field, _)) => Err(not_sent(invalid(&format!(
            "vngcloud: invalid input: {operation} requires {field}"
        )))),
        None => Ok(()),
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
fn require_change<T>(operation: &str, changed: bool) -> Result<(), Failure<T>> {
    if changed {
        Ok(())
    } else {
        Err(not_sent(invalid(&format!(
            "vngcloud: invalid input: {operation} requires at least one field to change"
        ))))
    }
}

fn missing_id<T>(id: &'static str, status: StatusCode) -> Failure<T> {
    let error = ApiError::without_fallback(
        id,
        Some(status.as_u16()),
        SafeText::new("", &[]),
        SafeText::new("create response had no id", &[]),
        false,
    );
    Failure::new(Error::from_api(error), None, WriteDispatch::MayHaveBeenSent)
}

fn create_failure<T, O>(operation: &'static str) -> impl FnOnce(Failure<T>) -> Failure<O> {
    move |failure| {
        let (error, _, dispatch) = failure.into_parts();
        if dispatch == WriteDispatch::MayHaveBeenSent
            && error
                .detail::<crate::wire::product::operation::RefusedGuard>()
                .is_some()
        {
            let resource = if operation == CREATE_ZONE {
                "hosted zone"
            } else {
                "record"
            };
            let detail = format!(
                "{operation}: {resource} creation could not be confirmed; list before creating it again"
            );
            return Failure::new(
                Error::new(crate::ErrorClass::NotSettled)
                    .with_detail(detail)
                    .with_cause(error),
                None,
                dispatch,
            );
        }
        let error = if dispatch == WriteDispatch::MayHaveBeenSent
            && !observed_status(&error).is_some_and(|status| status.is_client_error())
        {
            let api = error.api_error();
            let code = api.map_or("", ApiError::code);
            let message = format!(
                "{operation}: create may have already reached the server; list before creating it again: {}",
                failure_reason(&error)
            );
            Error::from_api(ApiError::without_fallback(
                api.map_or("", ApiError::operation),
                api.and_then(ApiError::status),
                SafeText::new(code, &[]),
                SafeText::new(&message, &[]),
                api.is_some_and(ApiError::retryable),
            ))
            .with_cause(error)
        } else {
            error
        };
        Failure::new(error, None, dispatch)
    }
}

fn observed_status(error: &Error) -> Option<StatusCode> {
    StatusCode::from_u16(error.api_error()?.observed_status()?).ok()
}

fn is_rejected(error: &Error) -> bool {
    observed_status(error).is_some_and(|status| {
        status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT && status.as_u16() != 499
    })
}

fn same_vpcs(actual: &[String], expected: &[String]) -> bool {
    let mut actual: Vec<_> = actual.iter().collect();
    let mut expected: Vec<_> = expected.iter().collect();
    actual.sort_unstable();
    expected.sort_unstable();
    actual == expected
}

fn matches_update(record: &Record, zone: &HostedZone, input: &UpdateRecordInput) -> bool {
    input.sub_domain.as_ref().is_none_or(|label| {
        let full = if label.is_empty() {
            zone.domain_name.clone()
        } else {
            format!("{label}.{}", zone.domain_name)
        };
        crate::go_text::go_equal_fold(&record.sub_domain, &full)
    }) && input
        .record_type
        .as_ref()
        .is_none_or(|kind| crate::go_text::go_equal_fold(&record.record_type, kind))
        && input.ttl.is_none_or(|ttl| record.ttl == Field::Value(ttl))
        && input
            .routing_policy
            .as_ref()
            .is_none_or(|policy| record.routing_policy == *policy)
        && input
            .values
            .as_ref()
            .is_none_or(|values| match_values(&record.value, values, &record.record_type))
        && input
            .sticky_session
            .is_none_or(|flag| record.enable_sticky_session == Some(Field::Value(flag)))
}

fn match_values(actual: &[RecordValue], expected: &[RecordValue], kind: &str) -> bool {
    actual.len() == expected.len()
        && actual.iter().zip(expected).all(|(actual, expected)| {
            (actual.value == expected.value
                || (kind == "MX" && crate::go_text::go_equal_fold(&actual.value, &expected.value)))
                && actual.location == expected.location
                && actual.weight == expected.weight
        })
}

#[cfg(test)]
mod case_tests {
    use super::*;

    #[test]
    fn record_update_uses_go_simple_fold() {
        let record = Record {
            record_type: "K".into(),
            ..Record::default()
        };
        let mut input = UpdateRecordInput::new("zone", "record");
        input.record_type = Some("k".into());
        assert!(matches_update(&record, &HostedZone::default(), &input));
    }
    #[test]
    fn subdomain_update_uses_go_simple_fold() {
        let record = Record {
            sub_domain: "K.example".into(),
            ..Record::default()
        };
        let zone = HostedZone {
            domain_name: "example".into(),
            ..HostedZone::default()
        };
        let mut input = UpdateRecordInput::new("zone", "record");
        input.sub_domain = Some("k".into());
        assert!(matches_update(&record, &zone, &input));
    }

    #[test]
    fn mx_value_uses_go_simple_fold() {
        let actual = [RecordValue {
            value: "K.example".into(),
            location: None,
            weight: None,
        }];
        let expected = [RecordValue {
            value: "k.example".into(),
            location: None,
            weight: None,
        }];
        assert!(match_values(&actual, &expected, "MX"));
        assert!(!match_values(&actual, &expected, "TXT"));
    }
}
