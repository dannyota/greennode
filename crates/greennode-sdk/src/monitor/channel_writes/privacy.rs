use super::{Channel, ChannelHeader, Evidence, Mutation, Secret};
use crate::Error;
use crate::model::wire::WireField;
use crate::monitor::privacy::{
    Authorization, CollectionError, JsonValue, check_budget, collect_json, collect_received,
    collect_url,
};
use crate::wire::product::options::PathIds;

pub(super) fn channel_values(
    address: &str,
    headers: &[ChannelHeader],
    raw_header: &str,
    reference: &str,
    otp: &Secret,
) -> Result<Evidence, CollectionError> {
    let mut evidence = Evidence::new();
    evidence.add_redaction(otp);
    evidence.add_redaction(&Secret::new(reference));
    add(&mut evidence, reference, false)?;
    collect_fields(&mut evidence, address, headers, raw_header, false)?;
    Ok(evidence)
}

pub(in crate::monitor) fn admit_channel_response(
    channel: &Channel,
    operation: &'static str,
    evidence: &Evidence,
    privacy: &mut Evidence,
) -> Result<(), Error> {
    collect_received(|| {
        collect_fields(
            privacy,
            &channel.address,
            &channel.headers,
            &channel.raw_header,
            true,
        )
    })
    .map_err(|error| error.into_error(operation, evidence))
}

fn collect_fields(
    evidence: &mut Evidence,
    address: &str,
    headers: &[ChannelHeader],
    raw_header: &str,
    received: bool,
) -> Result<(), CollectionError> {
    for value in [raw_header, address]
        .into_iter()
        .chain(headers.iter().map(|header| header.value.as_str()))
    {
        add(evidence, value, received)?;
    }
    if headers.is_empty() {
        collect_json(
            raw_header,
            |_| false,
            |value, _| match value {
                JsonValue::Text(text) => add(evidence, text, received),
                JsonValue::Number(text) => {
                    evidence.add_diagnostic_redaction(&Secret::new(text), received);
                    check_budget()
                }
            },
        )?;
    }
    check_budget()
}

fn add(evidence: &mut Evidence, value: &str, received: bool) -> Result<(), CollectionError> {
    check_budget()?;
    evidence.add_diagnostic_redaction(&Secret::new(value), received);
    collect_url(evidence, value, received, |_| true)?;
    if let Some(auth) = Authorization::of(value) {
        auth.collect(evidence, received)?;
    }
    check_budget()
}

pub(super) fn validate_channel(
    mutation: &Mutation,
    status: u16,
    channel: &mut Channel,
    evidence: &Evidence,
    privacy: &Evidence,
    (otp, code): (&Secret, &Secret),
) -> Result<(), Error> {
    let reflects_challenge = {
        let mut evidence = Evidence::new();
        evidence.add_redaction(otp);
        evidence.add_diagnostic_redaction(code, true);
        [&channel.address, &channel.raw_header]
            .into_iter()
            .any(|text| evidence.text_reflects(text))
            || channel
                .headers
                .iter()
                .any(|header| evidence.text_reflects(&header.key))
    };
    let ids = [&channel.id, &channel.metric_mapping_id];
    if reflects_challenge
        || !PathIds::WithUnderscore.allows(&channel.id)
        || ids
            .iter()
            .any(|id| evidence.id_reflects(id) || privacy.id_reflects(id))
        || [&channel.address, &channel.raw_header]
            .into_iter()
            .any(|text| evidence.text_reflects(text))
        || [
            &channel.name,
            &channel.r#type,
            &channel.created_date,
            &channel.updated_date,
        ]
        .into_iter()
        .any(|text| evidence.text_reflects(text) || privacy.text_reflects(text))
        || channel.headers.iter().any(|header| {
            evidence.text_reflects(&header.key) || evidence.text_reflects(&header.value)
        })
        || !channel.redact(evidence)
    {
        return Err(mutation.invalid(status, evidence));
    }
    Ok(())
}
