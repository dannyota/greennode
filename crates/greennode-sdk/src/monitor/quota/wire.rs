use std::collections::BTreeMap;

use crate::wire::product::{guard::SourceSet, output::PublicOutput};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;

use super::super::{
    Client,
    wire::{CredentialObserver, Family, Read, ReadBody, ReadGuards},
};
use super::charge::{ValidBody, charged_len, go_secrets};
use crate::wire::product::evidence::Evidence;
use crate::wire::strict_json::field_matches;
use crate::{Error, RequestContext};

const COMPOSITE_LIMIT: usize = 8 << 20;

pub(super) struct Reader<'a> {
    client: &'a Client,
    ctx: &'a RequestContext,
    budget: BodyBudget,
    pub(super) sources: Option<SourceSet>,
    pub(super) upstream: SourceSet,
    pub(super) read: Read,
    pub(super) observe: Option<CredentialObserver<'a>>,
    pub(super) target_lock: Option<&'a crate::wire::product::target_lock::TargetLock>,
    pub(super) evidence: Evidence,
}

impl<'a> Reader<'a> {
    pub(super) fn new(client: &'a Client, ctx: &'a RequestContext, id: &'static str) -> Self {
        Self {
            client,
            ctx,
            budget: BodyBudget::default(),
            sources: None,
            upstream: SourceSet::default(),
            read: Read {
                id,
                route: "",
                limit: 1 << 20,
                family: Family::Quota { no_redirect: true },
            },
            evidence: Evidence::new(),
            observe: None,
            target_lock: None,
        }
    }

    pub(super) async fn get_projected<T: crate::wire::product::operation::FlowOutput>(
        &mut self,
        route: &'static str,
        segments: &[&str],
        decode: impl FnOnce(&RawValue) -> Option<T>,
    ) -> Result<T, Error> {
        self.check_budget(segments)?;
        let read = Read { route, ..self.read };
        let budget = &mut self.budget;
        let cdn = self.client.session.cdn_key();
        let (_, value, _, _) = self
            .client
            .read_status_projected_body(
                self.ctx,
                &read,
                (segments, &[]),
                &mut self.evidence,
                ReadGuards {
                    sources: self.sources.as_ref(),
                    observe: self.observe,
                    ..ReadGuards::default()
                },
                |raw, evidence, body| {
                    budget.charge(&read, &raw, body, evidence, cdn)?;
                    decode(&raw).ok_or_else(|| read.invalid(evidence))
                },
            )
            .await
            .map_err(|error| self.delete_read_error(&read, segments, false, error))?;
        Ok(value)
    }

    pub(super) async fn source<T: Serialize + PublicOutput>(
        &mut self,
        route: &'static str,
        segments: &[&str],
        decode: impl FnOnce(&RawValue) -> Option<T>,
    ) -> Result<T, Error> {
        let (value, proof) = self
            .source_or_absence(route, segments, None, decode)
            .await?;
        self.sources
            .get_or_insert_with(SourceSet::default)
            .extend(&proof);
        Ok(value)
    }

    pub(super) async fn source_or_absence<T: Serialize + PublicOutput>(
        &mut self,
        route: &'static str,
        segments: &[&str],
        expected_absence: Option<&'static str>,
        decode: impl FnOnce(&RawValue) -> Option<T>,
    ) -> Result<(T, SourceSet), Error> {
        self.check_budget(segments)?;
        let read = Read { route, ..self.read };
        let mut sources = self.upstream.clone();
        if let Some(current) = &self.sources {
            sources.extend(current);
        }
        let target_lock = match self.target_lock {
            Some(lock)
                if route == "billing-api/v2/synthetic/{}/quota-detail"
                    && !lock.is_active().map_err(|error| *error)? =>
            {
                None
            }
            other => other,
        };
        let budget = &mut self.budget;
        let cdn = self.client.session.cdn_key();
        self.client
            .read_source_or_absence(
                self.ctx,
                &read,
                (segments, &[]),
                &mut self.evidence,
                ReadGuards {
                    accept_not_found: expected_absence.is_some(),
                    sources: Some(&sources),
                    observe: self.observe,
                    target_lock,
                    ..ReadGuards::default()
                },
                |raw, evidence, body| {
                    budget.charge(&read, &raw, body, evidence, cdn)?;
                    if let ReadBody::Absent(status) = body {
                        let matches = Object::of(&raw).is_some_and(|body| {
                            body.len() == 1
                                && body.text("message").is_some_and(|message| {
                                    Some(message.as_str()) == expected_absence
                                        && !evidence.text_reflects(&message)
                                })
                        });
                        if matches {
                            return Ok(None);
                        }
                        let notification_create = matches!(
                            read.id,
                            "monitor.QuoteCreateNotificationQuota"
                                | "monitor.CreateNotificationQuota"
                        );
                        return Err(read.error(
                            notification_create.then(|| status.as_u16()),
                            if notification_create {
                                "NotFound"
                            } else {
                                "InvalidResponse"
                            },
                            "quota response withheld",
                            false,
                            evidence,
                        ));
                    }
                    decode(&raw).map(Some).ok_or_else(|| read.invalid(evidence))
                },
            )
            .await
            .map_err(|error| {
                self.delete_read_error(&read, segments, expected_absence.is_some(), error)
            })
    }

    fn delete_read_error(
        &self,
        read: &Read,
        segments: &[&str],
        may_prove_absence: bool,
        error: Error,
    ) -> Error {
        if !matches!(
            read.id,
            "monitor.DeleteNotificationQuota" | "monitor.DeleteSyntheticQuota"
        ) || matches!(
            error.class(),
            crate::ErrorClass::Cancelled | crate::ErrorClass::DeadlineExceeded
        ) || error.is_credential_exhaustion()
            || !crate::wire::product::absence::is_not_found_diagnostic(&error)
        {
            return error;
        }
        let message = if read.route == "billing-api/v2/synthetic/{}/quota-detail" {
            "quota detail response withheld"
        } else {
            "quota response withheld"
        };
        if error.class() == crate::ErrorClass::InvalidInput
            || error
                .api_error()
                .is_some_and(crate::ApiError::is_invalid_response)
        {
            return error;
        }
        if error.receipt_refused() {
            return read
                .error(None, "InvalidResponse", message, false, &self.evidence)
                .with_cause(error);
        }
        let target =
            crate::wire::product::absence::AbsenceRoute::global(read.id, "GET", read.route);
        if may_prove_absence {
            match error.absence_sources(target, segments) {
                Ok(Some(_)) => return error,
                Ok(None) => {}
                Err(refusal) => return *refusal.into_error(error),
            }
        }
        read.error(None, "InvalidResponse", message, false, &self.evidence)
    }

    fn check_budget(&self, segments: &[&str]) -> Result<(), Error> {
        if self.budget.exhausted {
            return Err(self
                .read
                .error(
                    None,
                    "RequestFailed",
                    "quota retained body budget exhausted",
                    false,
                    &self.evidence,
                )
                .with_body_too_large());
        }
        if !segments.is_empty() && !self.evidence.can_retain_partial() {
            return Err(Error::new(crate::ErrorClass::Api)
                .with_outer_detail(crate::monitor::ErrorDetail::QuotaEvidenceIncomplete));
        }
        Ok(())
    }

    pub(super) fn invalid(&self) -> Error {
        self.read.invalid(&self.evidence)
    }

    pub(super) fn decode<T>(&self, decoded: Option<T>) -> Result<T, Error> {
        decoded.ok_or_else(|| self.invalid())
    }
}

#[derive(Default)]
struct BodyBudget {
    retained: usize,
    exhausted: bool,
}

impl BodyBudget {
    fn charge(
        &mut self,
        read: &Read,
        raw: &RawValue,
        body: ReadBody,
        evidence: &Evidence,
        cdn: Option<&crate::Secret>,
    ) -> Result<(), Error> {
        let valid = ValidBody::check(raw.get()).map_err(|()| {
            if let ReadBody::Absent(status) = body {
                read.error(
                    Some(status.as_u16()),
                    "NotFound",
                    "quota response had invalid structure",
                    false,
                    evidence,
                )
            } else {
                read.invalid(evidence)
            }
        })?;
        let secrets = go_secrets(evidence, cdn);
        let length = charged_len(&valid, &secrets).map_err(|()| read.invalid(evidence))?;
        if length > COMPOSITE_LIMIT - self.retained {
            self.exhausted = true;
            return Err(read
                .error(
                    Some(body.observed_status().as_u16()),
                    "ResponseTooLarge",
                    "quota retained body budget exceeded",
                    false,
                    evidence,
                )
                .with_body_too_large());
        }
        self.retained += length;
        Ok(())
    }
}

pub(super) struct Object<'a>(BTreeMap<String, &'a RawValue>);

impl<'a> Object<'a> {
    pub(super) fn of(raw: &'a RawValue) -> Option<Self> {
        serde_json::from_str(raw.get()).ok().map(Self)
    }

    pub(super) fn entries(self) -> impl Iterator<Item = (String, &'a RawValue)> {
        self.0.into_iter()
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn field(&self, key: &str) -> Option<Option<&'a RawValue>> {
        if self
            .0
            .keys()
            .any(|name| name != key && field_matches(name, key))
        {
            return None;
        }
        Some(self.0.get(key).copied())
    }

    pub(super) fn required(&self, key: &str) -> Option<&'a RawValue> {
        self.field(key)?
    }

    pub(super) fn text(&self, key: &str) -> Option<String> {
        let mut text = token::<String>(self.required(key)?)?;
        crate::monitor::redact_credential_key(&mut text);
        Some(text)
    }

    pub(super) fn integer(&self, key: &str) -> Option<i64> {
        integer(self.required(key)?)
    }

    pub(super) fn price(&self) -> Option<Option<f64>> {
        match self.field("price")?.map(RawValue::get) {
            None | Some("null") => Some(None),
            Some(raw) if number_token(raw) => {
                let value = raw.parse::<f64>().ok()?;
                let mantissa = raw.split(['e', 'E']).next()?;
                (value.is_finite()
                    && value >= 0.0
                    && (value != 0.0 || mantissa.trim_matches(['-', '0', '.']).is_empty()))
                .then_some(Some(value))
            }
            Some(_) => None,
        }
    }
}

pub(super) fn token<T: DeserializeOwned>(raw: &RawValue) -> Option<T> {
    serde_json::from_str(raw.get()).ok()
}

pub(super) fn array(raw: &RawValue) -> Option<Vec<&RawValue>> {
    serde_json::from_str(raw.get()).ok()
}

fn number_token(raw: &str) -> bool {
    matches!(raw.as_bytes().first(), Some(b'-' | b'0'..=b'9'))
}

pub(in crate::monitor) fn integer(value: &RawValue) -> Option<i64> {
    let raw = value.get();
    if raw.len() > 128 || !number_token(raw) {
        return None;
    }
    let (mantissa, exponent) = match raw.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (raw, 0),
    };
    if !(-1024..=1024).contains(&exponent) {
        return None;
    }
    let (negative, mantissa) = mantissa
        .strip_prefix('-')
        .map_or((false, mantissa), |value| (true, value));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some(0);
    }
    let scale = exponent - i32::try_from(fraction.len()).ok()?;
    let significant = if scale < 0 {
        let length = digits.len().checked_sub(scale.unsigned_abs() as usize)?;
        let (number, rest) = digits.split_at(length);
        if rest.bytes().any(|digit| digit != b'0') {
            return None;
        }
        number
    } else {
        digits
    };
    let magnitude = significant
        .parse::<u64>()
        .ok()?
        .checked_mul(10_u64.checked_pow(scale.max(0) as u32)?)?;
    let signed = if negative {
        -i128::from(magnitude)
    } else {
        i128::from(magnitude)
    };
    i64::try_from(signed).ok()
}

#[cfg(test)]
mod refusal_tests {
    use super::*;
    use crate::wire::product::operation::RefusedGuard;
    use crate::{Config, ConfigOptions, Secret};

    #[test]
    fn quota_delete_mapping_preserves_terminal_refusal() {
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("toy-token")),
        )
        .unwrap();
        let client = Client::new(&config);
        let ctx = RequestContext::new().0;
        let reader = Reader::new(&client, &ctx, "monitor.DeleteSyntheticQuota");
        let read = Read {
            route: "billing-api/v2/synthetic/{}/quota-detail",
            ..reader.read
        };
        let error = Error::new(crate::ErrorClass::InvalidInput)
            .with_cause(read.error(
                Some(404),
                "NotFound",
                "quota response withheld",
                false,
                &reader.evidence,
            ))
            .with_outer_detail(RefusedGuard);
        let mapped = reader.delete_read_error(&read, &["quota-1"], true, error);
        assert!(mapped.detail::<RefusedGuard>().is_some());
        assert_eq!(mapped.api_error().unwrap().code(), "NotFound");
    }
}
