use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use time::OffsetDateTime;

use super::Client;
use super::quota::{QuotaTimestamp, integer};
use super::response_times::{safe_time, serialize_time};
use super::wire::{Family, Read, ReadGuards, check_path_id, decode_typed, failure};
use crate::model::timestamp::{Layout, parse_timestamp};
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
    options::PathIds,
};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, ErrorClass, Failure, RequestContext};

const UPTIME: Read = Read {
    id: "monitor.GetCheckAlarm",
    route: "vmonitor-uptime-manager/v1/uptimes/{}",
    limit: 1 << 20,
    family: Family::CheckAlarm,
};
const DEFINITION: Read = Read {
    route: "vmonitor-api/api/v1/alarms/synthetic/metrics/mona/{}",
    ..UPTIME
};

/// Selects the check to read its current alarm state.
#[derive(Clone)]
pub struct GetCheckAlarmInput {
    /// Check identifier.
    pub check_id: String,
}

crate::error::debug_record!(GetCheckAlarmInput { check_id });

impl GetCheckAlarmInput {
    /// Selects a check by its identifier.
    pub fn new(check_id: impl Into<String>) -> Self {
        Self {
            check_id: check_id.into(),
        }
    }
}

/// Current check alarm and location states.
#[derive(Clone, Serialize)]
pub struct GetCheckAlarmOutput {
    /// The current alarm definition and its location states.
    #[serde(rename = "Alarm")]
    pub alarm: CheckAlarm,
}

crate::wire::product::output::public_fields!(GetCheckAlarmOutput { alarm });

/// Current state of the check's alarm definition.
#[derive(Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CheckAlarm {
    /// Alarm definition identifier.
    #[serde(rename = "ID")]
    pub id: String,
    /// Provider alarm status.
    pub status: String,
    /// Timestamp when the definition status changed.
    #[serde(serialize_with = "serialize_time")]
    pub status_updated_at: OffsetDateTime,
    /// Location states in provider order.
    pub locations: Vec<CheckLocationAlarm>,
}

crate::wire::product::output::public_fields!(CheckAlarm {
    id,
    status,
    status_updated_at,
    locations
});

/// State of one probe location's alarm.
#[derive(Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CheckLocationAlarm {
    /// Identifier of the location alarm.
    #[serde(rename = "AlarmID")]
    pub alarm_id: String,
    /// Probe location identifier.
    #[serde(rename = "LocationID")]
    pub location_id: String,
    /// Display name of the probe location.
    pub location_name: String,
    /// Provider location alarm state.
    pub state: String,
    /// Timestamp when the location state changed.
    #[serde(serialize_with = "serialize_time")]
    pub state_updated_at: OffsetDateTime,
    /// Last update timestamp.
    #[serde(serialize_with = "serialize_time")]
    pub updated_at: OffsetDateTime,
    /// Creation timestamp.
    #[serde(serialize_with = "serialize_time")]
    pub created_at: OffsetDateTime,
}

crate::wire::product::output::public_fields!(CheckLocationAlarm {
    alarm_id,
    location_id,
    location_name,
    state,
    state_updated_at,
    updated_at,
    created_at
});

#[derive(Deserialize)]
struct Snapshot {
    id: Option<String>,
    history_alarm: Option<String>,
    options: Option<CheckOptions>,
}

#[derive(Deserialize)]
struct CheckOptions {
    test_frequency: Option<Frequency>,
}

struct Frequency(i64);

impl<'de> Deserialize<'de> for Frequency {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let raw = <&RawValue>::deserialize(input)?;
        integer(raw)
            .filter(|value| *value > 0)
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom("invalid check frequency"))
    }
}

pub(super) struct AlarmTimestamp {
    wire: String,
    value: OffsetDateTime,
}

impl<'de> Deserialize<'de> for AlarmTimestamp {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let raw = <&RawValue>::deserialize(input)?;
        let invalid = || serde::de::Error::custom("invalid alarm timestamp");
        let wire = raw
            .get()
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'))
            .ok_or_else(invalid)?;
        let value = parse_timestamp(wire, Layout::Rfc3339).ok_or_else(invalid)?;
        Ok(Self {
            wire: wire.into(),
            value,
        })
    }
}

impl AlarmTimestamp {
    pub(super) fn screened(&self, evidence: &Evidence) -> Option<OffsetDateTime> {
        (self.value != QuotaTimestamp::default().0
            && !evidence.text_reflects(&self.wire)
            && safe_time(self.value, evidence))
        .then_some(self.value)
    }
}

#[derive(Deserialize)]
struct Envelope {
    data: Option<Definition>,
}

#[derive(Deserialize)]
struct Definition {
    id: Option<String>,
    status: Option<Status>,
    #[serde(default, deserialize_with = "super::wire::nullable_rows")]
    alarms: Option<Vec<Location>>,
}

#[derive(Deserialize)]
struct Status {
    status: Option<String>,
    status_updated_at: Option<AlarmTimestamp>,
}

#[derive(Default, Deserialize)]
struct Location {
    id: Option<String>,
    #[serde(default, deserialize_with = "super::wire::nullable_rows")]
    metrics: Option<Vec<Metric>>,
    state: Option<String>,
    state_updated_timestamp: Option<AlarmTimestamp>,
    updated_timestamp: Option<AlarmTimestamp>,
    created_timestamp: Option<AlarmTimestamp>,
}

#[derive(Default, Deserialize)]
struct Metric {
    dimensions: Option<LocationName>,
}

#[derive(Deserialize, PartialEq, Eq)]
struct LocationName {
    location_id: Option<String>,
    location_name: Option<String>,
}

macro_rules! object {
    ($($name:literal $(=> $shape:expr)?),+ $(,)?) => {
        Shape::Object(&[$(ShapeField {name: $name, shape: object!(@shape $($shape)?) }),+])
    };
    (@shape $shape:expr) => { $shape };
    (@shape) => { Shape::Any };
}

const SNAPSHOT: Shape<'static> =
    object!("id", "history_alarm", "options" => object!("test_frequency"));
const STATUS: Shape<'static> = object!("status", "status_updated_at");
const METRIC: Shape<'static> = object!("dimensions" => object!("location_id", "location_name"));
const LOCATION: Shape<'static> = object!("id", "metrics" => Shape::Array(&METRIC), "state", "state_updated_timestamp", "updated_timestamp", "created_timestamp");
const ENVELOPE: Shape<'static> =
    object!("data" => object!("id", "status" => STATUS, "alarms" => Shape::Array(&LOCATION)));

impl Client {
    /// Reads the alarm definition referenced by a check and projects its location states.
    pub async fn get_check_alarm(
        &self,
        ctx: &RequestContext,
        input: GetCheckAlarmInput,
    ) -> Result<GetCheckAlarmOutput, Failure<GetCheckAlarmOutput>> {
        crate::wire::product::exit::finish!("monitor.GetCheckAlarm", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; check_id);
            super::credit_inputs(&[&input.check_id]);
            check_path_id(UPTIME.id, "CheckID", &input.check_id)?;
            let (alarm, _, _) = self
                .read_alarm(ctx, UPTIME.id, &input.check_id, &mut Evidence::new())
                .await
                .map_err(failure)?;
            Ok(GetCheckAlarmOutput { alarm })
        }; monitor)
    }

    pub(super) async fn read_alarm(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        check_id: &str,
        evidence: &mut Evidence,
    ) -> Result<(CheckAlarm, i64, SourceSet), Error> {
        let uptime = Read { id: op, ..UPTIME };
        let definition = Read {
            id: op,
            ..DEFINITION
        };
        let (selected, mut sources) = self
            .read_source(
                ctx,
                &uptime,
                (&[check_id], &[]),
                evidence,
                ReadGuards::default(),
                |raw, evidence| {
                    let snapshot =
                        decode_typed::<Option<Snapshot>>(&raw, &SNAPSHOT, &uptime, evidence)?
                            .ok_or_else(|| uptime.invalid(evidence))?;
                    if snapshot.id.as_deref() != Some(check_id) || evidence.id_reflects(check_id) {
                        return Err(uptime.invalid(evidence));
                    }
                    let frequency = snapshot
                        .options
                        .and_then(|options| options.test_frequency)
                        .map(|value| value.0)
                        .ok_or_else(|| uptime.invalid(evidence))?;
                    let alarm_id = snapshot
                        .history_alarm
                        .ok_or_else(|| uptime.invalid(evidence))?;
                    if !alarm_id.is_empty() && !safe_id(&alarm_id, evidence) {
                        return Err(uptime.invalid(evidence));
                    }
                    Ok(AlarmSource {
                        alarm_id,
                        frequency,
                    })
                },
            )
            .await?;
        if selected.alarm_id.is_empty() {
            return decide_with_sources(evidence, &sources, |_| {
                Err(Error::new(ErrorClass::NotFound).with_cause(uptime.error(
                    None,
                    "NotFound",
                    "check has no alarm reference",
                    false,
                    evidence,
                )))
            })
            .map_err(|error| *error)?;
        }
        let reference = selected.alarm_id.as_str();
        let guards = ReadGuards {
            sources: Some(&sources),
            ..ReadGuards::default()
        };
        let project = |raw: Box<RawValue>, evidence: &Evidence| {
            let data = decode_typed::<Option<Envelope>>(&raw, &ENVELOPE, &definition, evidence)?
                .and_then(|envelope| envelope.data)
                .ok_or_else(|| definition.invalid(evidence))?;
            if !safe_id(reference, evidence) || evidence.id_reflects(check_id) {
                return Err(definition.invalid(evidence));
            }
            project_alarm(data, &definition, evidence)
        };
        let alarm = if op == UPTIME.id {
            let (_, alarm, _, _) = self
                .read_status_projected(
                    ctx,
                    &definition,
                    (&[reference], &[]),
                    evidence,
                    guards,
                    project,
                )
                .await?;
            decide_with_sources(evidence, &sources, |_| alarm).map_err(|error| *error)?
        } else {
            let (alarm, proof) = self
                .read_source(
                    ctx,
                    &definition,
                    (&[reference], &[]),
                    evidence,
                    guards,
                    project,
                )
                .await?;
            sources.extend(&proof);
            alarm
        };
        Ok((alarm, selected.frequency, sources))
    }
}

#[derive(Serialize)]
struct AlarmSource {
    alarm_id: String,
    frequency: i64,
}

crate::error::debug_record!(AlarmSource unit);

impl crate::wire::product::output::PublicOutput for AlarmSource {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.alarm_id, identifier, "alarm_id", "alarm_id")
            || scan.field(&self.frequency, identifier, "frequency", "frequency")
    }
}

fn project_alarm(
    definition: Definition,
    read: &Read,
    evidence: &Evidence,
) -> Result<CheckAlarm, Error> {
    let invalid = || read.invalid(evidence);
    let mut id = definition.id.ok_or_else(invalid)?;
    let wire_status = definition.status.ok_or_else(invalid)?;
    let mut status = wire_status.status.ok_or_else(invalid)?;
    if !PathIds::Strict.allows(&id)
        || evidence.id_reflects(&id)
        || status.is_empty()
        || !super::redact_provider_text(&mut status, evidence)
    {
        return Err(invalid());
    }
    let status_updated_at = wire_status
        .status_updated_at
        .and_then(|date| date.screened(evidence))
        .ok_or_else(invalid)?;
    let alarms = definition.alarms.ok_or_else(invalid)?;
    if alarms.len() > 64 {
        return Err(read.error(
            Some(200),
            "FanOutLimitExceeded",
            "check alarm response rejected; body withheld",
            false,
            evidence,
        ));
    }
    let mut locations = Vec::with_capacity(alarms.len());
    let mut location_ids = HashSet::new();
    let mut alarm_ids = HashSet::new();
    for wire in alarms {
        let location = project_location(wire, evidence).ok_or_else(invalid)?;
        if !location_ids.insert(location.location_id.clone())
            || !alarm_ids.insert(location.alarm_id.clone())
        {
            return Err(invalid());
        }
        locations.push(location);
    }
    super::redact_credential_key(&mut id);
    if evidence.id_reflects(&id) {
        return Err(invalid());
    }
    Ok(CheckAlarm {
        id,
        status,
        status_updated_at,
        locations,
    })
}

fn project_location(wire: Location, evidence: &Evidence) -> Option<CheckLocationAlarm> {
    let mut metrics = wire.metrics?.into_iter();
    let first = metrics.next()?.dimensions?;
    let id = wire.id?;
    let mut state = wire.state?;
    if metrics.any(|metric| metric.dimensions.as_ref() != Some(&first)) {
        return None;
    }
    let location_id = first.location_id?;
    let mut location_name = first.location_name?;
    if !safe_id(&id, evidence)
        || !safe_id(&location_id, evidence)
        || location_name.is_empty()
        || state.is_empty()
        || !super::redact_provider_text(&mut location_name, evidence)
        || !super::redact_provider_text(&mut state, evidence)
    {
        return None;
    }
    Some(CheckLocationAlarm {
        alarm_id: id,
        location_id,
        location_name,
        state,
        state_updated_at: wire.state_updated_timestamp?.screened(evidence)?,
        updated_at: wire.updated_timestamp?.screened(evidence)?,
        created_at: wire.created_timestamp?.screened(evidence)?,
    })
}

pub(super) fn safe_id(id: &str, evidence: &Evidence) -> bool {
    PathIds::Strict.allows(id) && !super::withholds_credential_key(id) && !evidence.id_reflects(id)
}
