use std::collections::BTreeMap;

use super::mutation::Mutation;
use super::wire::input_error;
use super::{Alarm, AlarmFilter, LogAlarmDetail, LogAlarmResend, ResponseField};
use crate::wire::product::{evidence::Evidence, options::PathIds};
use crate::{Error, Failure};
use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::{Value, json, value::RawValue};

pub(super) struct Body<'a> {
    fields: BTreeMap<String, Value>,
    filter: Option<&'a RawValue>,
}

impl Serialize for Body<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut output = serializer
            .serialize_map(Some(self.fields.len() + usize::from(self.filter.is_some())))?;
        for (name, value) in &self.fields {
            output.serialize_entry(name, &crate::model::sorted_value::sorted(value))?;
        }
        if let Some(filter) = self.filter {
            output.serialize_entry("filter", filter)?;
        }
        output.end()
    }
}

pub(super) fn body<'a>(
    alarm: &Alarm,
    detail: &'a LogAlarmDetail,
    update: bool,
    send_resend: bool,
) -> Option<Body<'a>> {
    let threshold = number(detail.threshold_value)?;
    let threshold_text = crate::output_number::f64(threshold, crate::output_number::Style::Fixed)?;
    let op = match detail.condition.as_str() {
        "gt" => ">",
        "gte" => " >= ",
        "lt" => "<",
        "lte" => " <= ",
        _ => "",
    };
    let label = if detail.threshold_type == "metric_aggregation" {
        format!("{}[{}]", detail.agg_type, detail.agg_field)
    } else {
        "query".into()
    };
    let reason = format!("{label}({}) {op}{threshold_text}", detail.query_string);
    let group = (!detail.group_by_field.is_empty()).then_some(&detail.group_by_field);
    let Value::Object(mut object) = json!({"name":alarm.name,"description":alarm.description,"severity":alarm.severity,
        "logProjectId":detail.log_project_id,"projectName":detail.log_project_name,"zone":"", "queryString":detail.query_string,
        "logSearchQuery":detail.raw_log_search_query,"thresholdType":detail.threshold_type,"condition":detail.condition,
        "thresholdValue":threshold,"timeFrame":number(detail.time_frame)?,"groupByField":group,"reason":reason,
        "inAlarm":join_ids(&detail.in_alarm),"ok":join_ids(&detail.ok),"undetermined":"","resendStatus":detail.resend.statuses.join(","),
    }) else {
        return None;
    };
    if !detail.id.is_empty() {
        object.insert("id".into(), json!(detail.id));
    }
    if update {
        object.insert("logProject".into(), json!(detail.log_project_id));
        object.insert("logProjectName".into(), json!(detail.log_project_name));
    }
    if !detail.agg_field.is_empty() {
        object.insert("metricAggKey".into(), json!(detail.agg_field));
    }
    if !detail.agg_type.is_empty() {
        object.insert("metricAggType".into(), json!(detail.agg_type));
    }
    if send_resend {
        object.insert(
            "resendEnabled".into(),
            json!(number(detail.resend.enabled)?),
        );
        object.insert("resendPeriod".into(), json!(number(detail.resend.period)?));
        object.insert("resendTimes".into(), json!(number(detail.resend.times)?));
    }
    Some(Body {
        fields: object.into_iter().collect(),
        filter: detail.filter.0.as_deref(),
    })
}

pub(super) fn validate_request(
    mutation: &Mutation,
    alarm: &Alarm,
    detail: &LogAlarmDetail,
    wire: &Body<'_>,
    evidence: &Evidence,
) -> Result<(), Error> {
    if [&alarm.id, &detail.id, &detail.log_project_id]
        .into_iter()
        .chain(&detail.in_alarm)
        .chain(&detail.ok)
        .any(|id| evidence.id_reflects(id))
        || evidence.output_reflects(&Value::Object(wire.fields.clone().into_iter().collect()))
        || wire.filter.is_some_and(|filter| {
            !evidence
                .go_peer_body_screen(filter.get().as_bytes())
                .is_clean()
        })
    {
        return Err(usage(mutation.id, "request operand withheld"));
    }
    if evidence.text_reflects(
        &crate::output_number::f64(
            number(detail.threshold_value)
                .ok_or_else(|| usage(mutation.id, "ThresholdValue must be finite"))?,
            crate::output_number::Style::Fixed,
        )
        .ok_or_else(|| usage(mutation.id, "ThresholdValue must be finite"))?,
    ) {
        return Err(usage(mutation.id, "request operand withheld"));
    }
    Ok(())
}

pub(super) fn validate_threshold<T>(op: &str, value: f64) -> Result<(), Failure<T>> {
    if !value.is_finite() {
        return Err(super::mutation::not_sent(input_error(format!(
            "vngcloud: invalid input: {op} requires ThresholdValue a finite number"
        ))));
    }
    Ok(())
}

pub(super) fn validate_channels<T>(
    op: &str,
    field: &str,
    ids: &[String],
) -> Result<(), Failure<T>> {
    if ids.iter().any(|id| !PathIds::Strict.allows(id)) {
        return Err(super::mutation::before_write(super::wire::path_id_failure(
            op, field,
        )));
    }
    Ok(())
}

pub(super) fn validate_filter(op: &str, query: &str, filter: &AlarmFilter) -> Result<(), Error> {
    if query.is_empty() != filter.0.is_none() {
        return Err(usage(
            op,
            "QueryString and Filter must both be set or both left empty",
        ));
    }
    if filter.0.as_ref().is_some_and(|raw| {
        crate::go_json::has_reserved_key(raw.get().as_bytes())
            || !raw.get().starts_with('{')
            || crate::wire::product::lossy::validate(
                raw.get().as_bytes(),
                raw.get().len(),
                |body, limit| crate::wire::strict_json::validate(body, &[], limit),
            )
            .is_err()
    }) {
        return Err(usage(op, "Filter must be a JSON object"));
    }
    Ok(())
}

pub(super) fn prepare_filter(op: &str, filter: &mut AlarmFilter) -> Result<(), Error> {
    let Some(raw) = filter.0.as_deref() else {
        return Ok(());
    };
    let invalid = |_| usage(op, "Filter cannot be encoded");
    let mut encoded = Vec::new();
    raw.serialize(&mut serde_json::Serializer::with_formatter(
        &mut encoded,
        crate::quote::go_marshal::GoMarshal,
    ))
    .map_err(invalid)?;
    filter.0 = Some(serde_json::from_slice(&encoded).map_err(invalid)?);
    Ok(())
}

#[derive(Serialize)]
struct Filter<T> {
    #[serde(rename = "type")]
    kind: &'static str,
    value: T,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OuterFilter<'a> {
    filter: [(); 0],
    should: [(); 0],
    must: [Filter<InnerFilter<'a>>; 1],
    must_not: [(); 0],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InnerFilter<'a> {
    filter: [(); 0],
    must: [Filter<Phrase<'a>>; 1],
    should: [(); 0],
    must_not: [(); 0],
}

#[derive(Serialize)]
struct Phrase<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    query: &'a str,
    lenient: bool,
}

pub(super) fn default_filter(query: &str) -> Result<AlarmFilter, serde_json::Error> {
    if query.is_empty() {
        let raw = serde_json::from_str(
            r#"{"type":"bool","value":{"filter":[],"should":[],"must":[],"mustNot":[]}}"#,
        )?;
        return Ok(AlarmFilter(Some(raw)));
    }
    let filter = Filter {
        kind: "bool",
        value: OuterFilter {
            filter: [],
            should: [],
            must: [Filter {
                kind: "bool",
                value: InnerFilter {
                    filter: [],
                    must: [Filter {
                        kind: "multi_match",
                        value: Phrase {
                            kind: "phrase",
                            query,
                            lenient: true,
                        },
                    }],
                    should: [],
                    must_not: [],
                },
            }],
            must_not: [],
        },
    };
    let mut bytes = Vec::new();
    filter.serialize(&mut serde_json::Serializer::with_formatter(
        &mut bytes,
        crate::quote::go_marshal::GoMarshal,
    ))?;
    serde_json::from_slice(&bytes).map(|raw| AlarmFilter(Some(raw)))
}
pub(super) fn default_resend() -> LogAlarmResend {
    LogAlarmResend {
        statuses: vec!["ALARM".into()],
        period: ResponseField::Value(30),
        ..Default::default()
    }
}
pub(super) fn number<T: Copy>(value: ResponseField<T>) -> Option<T> {
    match value {
        ResponseField::Value(value) => Some(value),
        ResponseField::Redacted => None,
    }
}
pub(super) fn usage(op: &str, message: &str) -> Error {
    input_error(format!("vngcloud: invalid input: {op}: {message}"))
}
fn join_ids(ids: &[String]) -> String {
    ids.iter().flat_map(|id| [id.as_str(), ","]).collect()
}

#[cfg(test)]
mod tests {
    use super::default_filter;

    #[test]
    fn generated_filters_match_the_go_bytes_used_for_screening() {
        for (query, expected) in [
            (
                "",
                r#"{"type":"bool","value":{"filter":[],"should":[],"must":[],"mustNot":[]}}"#,
            ),
            (
                "<event>",
                r#"{"type":"bool","value":{"filter":[],"should":[],"must":[{"type":"bool","value":{"filter":[],"must":[{"type":"multi_match","value":{"type":"phrase","query":"\u003cevent\u003e","lenient":true}}],"should":[],"mustNot":[]}}],"mustNot":[]}}"#,
            ),
        ] {
            let filter = default_filter(query).unwrap().0.unwrap();
            assert!(filter.get() == expected, "generated filter differs from Go");
        }
    }
}
