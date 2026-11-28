use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use super::Client;
use super::quota::{QuotaTimestamp, integer};
use super::response_times::{safe_time, serialize_time};
use super::wire::{Family, Read, check_path_id, decode_typed, failure};
use crate::wire::product::{evidence::Evidence, options::PathIds};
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
        let value = parse_timestamp(wire).ok_or_else(invalid)?;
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
        crate::wire::product::exit::finish!(async {
            super::credit_inputs(&[&input.check_id]);
            check_path_id(UPTIME.id, "CheckID", &input.check_id)?;
            let (alarm, _) = self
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
    ) -> Result<(CheckAlarm, i64), Error> {
        let uptime = Read { id: op, ..UPTIME };
        let definition = Read {
            id: op,
            ..DEFINITION
        };
        let raw = self.read(ctx, &uptime, &[check_id], &[], evidence).await?;
        let snapshot = decode_typed::<Option<Snapshot>>(&raw, &SNAPSHOT, &uptime, evidence)?
            .ok_or_else(|| uptime.invalid(evidence))?;
        let frequency = snapshot
            .options
            .and_then(|options| options.test_frequency)
            .map(|value| value.0)
            .ok_or_else(|| uptime.invalid(evidence))?;
        if snapshot.id.as_deref() != Some(check_id) || evidence.id_reflects(check_id) {
            return Err(uptime.invalid(evidence));
        }
        let reference = snapshot
            .history_alarm
            .ok_or_else(|| uptime.invalid(evidence))?;
        if reference.is_empty() {
            return Err(Error::new(ErrorClass::NotFound).with_cause(uptime.error(
                None,
                "NotFound",
                "check has no alarm reference",
                false,
                evidence,
            )));
        }
        if !safe_id(&reference, evidence) {
            return Err(uptime.invalid(evidence));
        }
        let raw = self
            .read(ctx, &definition, &[&reference], &[], evidence)
            .await?;
        let data = decode_typed::<Option<Envelope>>(&raw, &ENVELOPE, &definition, evidence)?
            .and_then(|envelope| envelope.data)
            .ok_or_else(|| definition.invalid(evidence))?;
        if !safe_id(&reference, evidence) || evidence.id_reflects(check_id) {
            return Err(definition.invalid(evidence));
        }
        Ok((project_alarm(data, &definition, evidence)?, frequency))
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

pub(super) fn parse_timestamp(text: &str) -> Option<OffsetDateTime> {
    let bytes = text.as_bytes();
    if bytes.get(10) != Some(&b'T') || text.ends_with('z') {
        return None;
    }
    let mut normalized = text.replace(',', ".");
    if bytes.get(11).is_some_and(u8::is_ascii_digit) && bytes.get(12) == Some(&b':') {
        normalized.insert(11, '0');
    }
    if normalized.as_bytes().get(17..19) == Some(b"60") {
        return None;
    }
    OffsetDateTime::parse(&normalized, &Rfc3339)
        .ok()
        .or_else(|| with_offset_carry(&normalized))
}

fn with_offset_carry(text: &str) -> Option<OffsetDateTime> {
    let start = text.len().checked_sub(6)?;
    let [sign, h1, h2, b':', m1, m2] = text.as_bytes().get(start..)? else {
        return None;
    };
    let sign = match sign {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let pair = |first: &u8, second: &u8| {
        (first.is_ascii_digit() && second.is_ascii_digit())
            .then(|| i32::from(first - b'0') * 10 + i32::from(second - b'0'))
    };
    let hour = pair(h1, h2)?;
    let minute = pair(m1, m2)?;
    if hour > 24 || minute > 60 {
        return None;
    }
    let offset = UtcOffset::from_whole_seconds(sign * (hour * 3600 + minute * 60)).ok()?;
    let local = OffsetDateTime::parse(&format!("{}Z", text.get(..start)?), &Rfc3339).ok()?;
    Some(local.replace_offset(offset))
}

pub(super) fn safe_id(id: &str, evidence: &Evidence) -> bool {
    PathIds::Strict.allows(id) && !super::withholds_credential_key(id) && !evidence.id_reflects(id)
}
