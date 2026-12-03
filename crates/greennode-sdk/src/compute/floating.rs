use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::time::Duration;

use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

use crate::network::{exposure_invalid, read_security_group_exposure_with_sources};
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
    options::{AttemptCheck, PathIds},
    response::{BodyMatcher, ScanBudget, active_budget},
};
use crate::wire::strict_json::{self, field_matches};
use crate::{Error, RequestContext};

use super::quotes::path_id;
use super::wire::{api, invalid_input};
use super::{Client, Server};

mod quote;
pub(super) use quote::FloatingWatch;

const MAX_GROUPS: usize = 64;
const MAX_RULES: usize = 4096;
const LOGIN_PORTS: [u16; 4] = [22, 234, 3389, 3490];
const RULE_FIELDS: [&str; 7] = [
    "direction",
    "etherType",
    "protocol",
    "portRangeMin",
    "portRangeMax",
    "remoteIpPrefix",
    "remoteGroupId",
];

/// The requested floating IP could expose guest login, or the rules could not establish restricted login access.
#[derive(Clone, Copy)]
pub struct OpenLogin;

crate::error::debug_record!(OpenLogin unit);

pub(super) fn groups<'a>(operation: &str, ids: &'a [String]) -> Result<Vec<&'a str>, Box<Error>> {
    let mut seen = HashSet::new();
    let mut groups = Vec::new();
    for id in ids {
        path_id(operation, "SecurityGroupIDs", id)?;
        if groups.len() <= MAX_GROUPS && seen.insert(id.as_str()) {
            groups.push(id.as_str());
        }
    }
    if !(1..=MAX_GROUPS).contains(&groups.len()) {
        return Err(Box::new(invalid_input(&format!(
            "{operation} requires 1 to 64 security groups"
        ))));
    }
    Ok(groups)
}

impl Client {
    pub(super) async fn exposure_snapshot(
        &self,
        ctx: &RequestContext,
        groups: &[&str],
        allow_open_login: bool,
        evidence: &mut Evidence,
        attempt_check: Option<AttemptCheck<'_>>,
        incoming: &SourceSet,
    ) -> Result<([u8; 32], SourceSet), Box<Error>> {
        let ctx = self.server_deadline(ctx);
        let mut digest = Sha256::new();
        let mut rules = Vec::new();
        let mut sources = incoming.clone();
        for id in groups {
            let (documents, next_sources) = read_security_group_exposure_with_sources(
                &self.session,
                &ctx,
                id,
                evidence,
                attempt_check,
                MAX_RULES - rules.len(),
                &sources,
            )
            .await?;
            sources = next_sources;
            if documents.rules.len() > MAX_RULES - rules.len() {
                return Err(exposure_invalid(evidence));
            }
            hash_raw(&documents.group, &mut digest).map_err(|_| exposure_invalid(evidence))?;
            digest.update(documents.rules.len().to_be_bytes());
            for rule in documents.rules {
                if let Some(end) = ctx.check(self.session.clock()) {
                    return Err(Box::new(end.into()));
                }
                check_rule_keys(&rule).map_err(|()| exposure_invalid(evidence))?;
                hash_raw(&rule, &mut digest).map_err(|_| exposure_invalid(evidence))?;
                rules.push(rule);
            }
        }
        if let Some(end) = ctx.check(self.session.clock()) {
            return Err(Box::new(end.into()));
        }
        decide_with_sources(evidence, &sources, |decision| {
            if allow_open_login {
                return Ok(());
            }
            check_exposure(
                rules.iter().map(Box::as_ref),
                decision.evidence(),
                &ctx,
                self.session.clock(),
            )
        })??;
        let digest = digest.finalize().into();
        if let Some(end) = ctx.check(self.session.clock()) {
            return Err(Box::new(end.into()));
        }
        Ok((digest, sources))
    }
}

fn check_rule_keys(raw: &RawValue) -> Result<(), ()> {
    let fields = RULE_FIELDS.map(|name| strict_json::Field {
        name,
        children: &[],
    });
    strict_json::validate(raw.get().as_bytes(), &fields, 8 << 20).map_err(|_| ())?;
    let object: BTreeMap<String, &RawValue> = serde_json::from_str(raw.get()).map_err(|_| ())?;
    if object.keys().any(|key| {
        RULE_FIELDS
            .iter()
            .any(|field| key != field && field_matches(key, field))
    }) {
        return Err(());
    }
    Ok(())
}

fn hash_raw(raw: &RawValue, digest: &mut Sha256) -> Result<(), serde_json::Error> {
    let text = raw.get();
    match text.as_bytes().first() {
        Some(b'{') => {
            let fields: BTreeMap<String, &RawValue> = serde_json::from_str(text)?;
            digest.update(b"{");
            digest.update(fields.len().to_be_bytes());
            for (key, value) in fields {
                digest.update(key.len().to_be_bytes());
                digest.update(key.as_bytes());
                hash_raw(value, digest)?;
            }
        }
        Some(b'[') => {
            let fields: Vec<&RawValue> = serde_json::from_str(text)?;
            digest.update(b"[");
            digest.update(fields.len().to_be_bytes());
            for value in fields {
                hash_raw(value, digest)?;
            }
        }
        Some(b'"') => {
            let value = zeroize::Zeroizing::new(serde_json::from_str::<String>(text)?);
            digest.update(b"\"");
            digest.update(value.len().to_be_bytes());
            digest.update(value.as_bytes());
        }
        _ => {
            digest.update(b"#");
            digest.update(text.len().to_be_bytes());
            digest.update(text.as_bytes());
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    direction: String,
    ether_type: String,
    protocol: String,
    port_range_min: Option<crate::model::wire::Field<i64>>,
    port_range_max: Option<crate::model::wire::Field<i64>>,
    remote_ip_prefix: String,
    remote_group_id: String,
}

fn check_exposure<'a>(
    rules: impl Iterator<Item = &'a RawValue>,
    evidence: &Evidence,
    ctx: &RequestContext,
    clock: &dyn crate::Clock,
) -> Result<(), Box<Error>> {
    let unsupported = || open_login("unsupported rule encoding", evidence);
    let mut spans: BTreeMap<(bool, u16), Vec<(u128, u128)>> = BTreeMap::new();
    for raw in rules {
        if let Some(end) = ctx.check(clock) {
            return Err(Box::new(end.into()));
        }
        let rule: Rule = serde_json::from_str(raw.get()).map_err(|_| unsupported())?;
        if !matches!(rule.direction.as_str(), "ingress" | "egress")
            || !matches!(rule.ether_type.as_str(), "IPv4" | "IPv6")
            || rule.remote_group_id.is_empty()
        {
            return Err(unsupported());
        }
        let protocol = crate::go_text::go_lower(&rule.protocol);
        let any = protocol == "any";
        if !any && protocol != "tcp" {
            let mut bytes = rule.protocol.bytes();
            if rule.protocol.len() <= 16
                && bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
                && bytes.all(|byte| byte.is_ascii_alphanumeric())
            {
                return Err(open_login(
                    &format!("unsupported rule encoding (protocol {:?})", rule.protocol),
                    evidence,
                ));
            }
            return Err(unsupported());
        }
        let bounds = (
            u16::try_from(rule.port_range_min.ok_or_else(unsupported)?.0)
                .map_err(|_| unsupported())?,
            u16::try_from(rule.port_range_max.ok_or_else(unsupported)?.0)
                .map_err(|_| unsupported())?,
        );
        if bounds.0 > bounds.1 || ((any || bounds.0 == 0) && bounds != (0, u16::MAX)) {
            return Err(unsupported());
        }
        let ipv4 = rule.ether_type == "IPv4";
        let interval = prefix_interval(&rule.remote_ip_prefix, ipv4).ok_or_else(unsupported)?;
        if rule.direction == "ingress" {
            for port in LOGIN_PORTS {
                if (bounds.0..=bounds.1).contains(&port) {
                    spans.entry((ipv4, port)).or_default().push(interval);
                }
            }
        }
    }
    for ((ipv4, _), mut intervals) in spans {
        let last = if ipv4 {
            u128::from(u32::MAX)
        } else {
            u128::MAX
        };
        if covers_all(&mut intervals, last) {
            return Err(open_login("port open to the internet", evidence));
        }
    }
    Ok(())
}

fn prefix_interval(prefix: &str, ipv4: bool) -> Option<(u128, u128)> {
    let (address, bits) = prefix.split_once('/')?;
    if bits.is_empty()
        || (bits.len() > 1 && bits.starts_with('0'))
        || !bits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let bits = bits.parse::<u32>().ok()?;
    let (number, width, full) = match address.parse::<IpAddr>().ok()? {
        IpAddr::V4(address) if ipv4 => {
            (u128::from(u32::from(address)), 32_u32, u128::from(u32::MAX))
        }
        IpAddr::V6(address) if !ipv4 && address.to_ipv4_mapped().is_none() => {
            (u128::from(address), 128_u32, u128::MAX)
        }
        _ => return None,
    };
    let host = width.checked_sub(bits)?;
    let mask = u128::MAX.checked_shl(host).unwrap_or_default() & full;
    Some((number & mask, number | (full & !mask)))
}

fn covers_all(intervals: &mut [(u128, u128)], last: u128) -> bool {
    intervals.sort_unstable();
    let mut next = 0_u128;
    for &(first, end) in intervals.iter() {
        if first > next {
            return false;
        }
        if end == last {
            return true;
        }
        next = next.max(end.saturating_add(1));
    }
    false
}

fn open_login(reason: &str, evidence: &Evidence) -> Box<Error> {
    Box::new(
        api(
            "",
            None,
            "OpenLogin",
            &format!("floating IP: login exposure refused: {reason}"),
            evidence,
        )
        .with_detail(OpenLogin),
    )
}

pub(super) fn address_settled(server: &Server, evidence: &Evidence) -> bool {
    if !crate::go_text::go_equal_fold(&server.status, "ACTIVE") || server.public_ip.is_empty() {
        return false;
    }
    let interfaces = server.internal_interfaces.as_deref().unwrap_or_default();
    let budget = active_budget().unwrap_or_else(|| ScanBudget::new(interfaces.len()));
    let matcher = BodyMatcher::shared(evidence.credentials(), &budget);
    if !budget.credit(server.public_ip.len())
        || matcher.reflects(server.public_ip.as_bytes(), false)
    {
        return false;
    }
    let mut id = None;
    for nic in interfaces {
        if !budget.charge(1) {
            return false;
        }
        let address = nic.floating_ip.as_str();
        let candidate = nic.floating_ipid.as_str();
        if address.is_empty() && candidate.is_empty() {
            continue;
        }
        let bytes = address.len() + candidate.len();
        if !budget.credit(bytes)
            || !budget.charge(bytes)
            || !PathIds::Strict.allows(candidate)
            || matcher.reflects(candidate.as_bytes(), true)
            || matcher.reflects(address.as_bytes(), false)
            || !address
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().to_string() == server.public_ip)
            || id.is_some_and(|previous| previous != candidate)
        {
            return false;
        }
        id = Some(candidate);
    }
    id.is_some()
}

pub(super) const ADDRESS_WAIT: Duration = Duration::from_secs(120);

pub(super) fn can_return_server(server: &Server, evidence: &Evidence) -> bool {
    evidence.can_retain_partial() && !evidence.serialized_output_reflects(server)
}
