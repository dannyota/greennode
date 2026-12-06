use std::collections::{BTreeMap, HashSet};

use super::super::{inventory::source_options, mutations::strict_field, wire::Fields};
use crate::config::Session;
use crate::error::SafeText;
use crate::model::wire::decode_lenient;
use crate::wire::product::options::{AttemptCheck, Options, PathIds};
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
    output::PublicOutput,
    sender::Response,
};
use crate::wire::strict_json;
use crate::{ApiError, Error, ErrorClass, Failure, List, RequestContext};
use serde_json::value::RawValue;

use super::super::{Client, failure};
use super::models::*;
use super::wire::{RawRead, Read, Reads, Style, Walk, fallback_sources, field, objects, read_text};

pub(super) const LIST_ACLS: Read = Read::new(
    "network.ListNetworkACLs",
    "v2/{}/network-acl/list",
    Style::Inventory,
);
pub(super) const GET_ACL: Read = Read::new(
    "network.GetNetworkACL",
    "v2/{}/network-acl/{}",
    Style::Protected,
)
.with_fallback();
const ACL_STATE: Read = Read::new("network.GetNetworkACL", "", Style::Inventory);
const LIST_GROUPS: Read = Read::new(
    "network.ListSecurityGroups",
    "v2/{}/secgroups",
    Style::Inventory,
);
const GET_GROUP: Read = Read::new(
    "network.GetSecurityGroup",
    "v2/{}/secgroups/{}",
    Style::Protected,
);
const LIST_RULES: Read = Read::new(
    "network.ListSecurityGroupRules",
    "v2/{}/secgroups/{}/secGroupRules",
    Style::Protected,
);
const ALL_RULES: Read = Read::new("network.ListAllSecurityGroupRules", "", Style::Inventory);

#[expect(
    clippy::result_large_err,
    reason = "SDK failures are returned by value"
)]
impl Client {
    /// Reads one page of the network ACL inventory.
    pub async fn list_network_acls(
        &self,
        ctx: &RequestContext,
        input: ListNetworkAclsInput,
    ) -> Result<ListNetworkAclsOutput, Failure<ListNetworkAclsOutput>> {
        crate::wire::product::exit::finish!("network.ListNetworkACLs", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session
                .record_origin_input(&input, Some(&ListNetworkAclsInput::default()));
            let mut reads = Reads::new(self, ctx).map_err(failure)?;
            let page = reads
                .page(LIST_ACLS, &input.name, input.page, input.size)
                .await
                .map_err(failure)?;
            reads.sanitize_page(LIST_ACLS, page).map_err(failure)
        })
    }

    /// Reads a network ACL, checking complete inventory if the detail request returns a server error.
    pub async fn get_network_acl(
        &self,
        ctx: &RequestContext,
        input: GetNetworkAclInput,
    ) -> Result<GetNetworkAclOutput, Failure<GetNetworkAclOutput>> {
        crate::wire::product::exit::finish!("network.GetNetworkACL", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            let id = &input.network_acl_id;
            GET_ACL.path("NetworkACLID", id).map_err(failure)?;
            let mut reads = Reads::new(self, ctx).map_err(failure)?;
            let result = reads.decode(GET_ACL, &[id], |raw| parse_acl(raw, id)).await;
            let acl = match result {
                Ok(Some(acl)) => reads.sanitize(GET_ACL, acl).map_err(failure)?,
                Ok(None) => return Err(failure(reads.invalid(ACL_STATE))),
                Err(error) => {
                    let trigger = match fallback_sources(&error) {
                        Ok(trigger) => trigger.cloned(),
                        Err(crate::error::terminal::Refused) => {
                            return Err(failure(reads.screen(error.into_terminal())));
                        }
                    };
                    if let Some(trigger) = &trigger
                        && let Ok((acls, mut sources)) = reads
                            .complete_in(
                                ctx,
                                Walk {
                                    read: LIST_ACLS,
                                    invalid_read: LIST_ACLS,
                                    path_ids: PathIds::Strict,
                                    identity: |acl: &NetworkAcl| &acl.uuid,
                                    validate: |_| Ok(()),
                                },
                                trigger.clone(),
                                None,
                            )
                            .await
                    {
                        sources.extend(trigger);
                        let absent = decide_with_sources(reads.evidence(), &sources, |_| {
                            acls.iter().all(|acl| acl.uuid != *id && acl.id != *id).then(|| {
                                let message = format!(
                                    "vngcloud: resource not found: network.GetNetworkACL: network ACL {id}"
                                );
                                let not_found = Error::new(ErrorClass::NotFound).with_cause(
                                    Error::from_api(ApiError::without_fallback(
                                        "", None, SafeText::new("NotFound", &[]),
                                        SafeText::new(&message, &[]), false,
                                    )),
                                );
                                reads.screen(not_found)
                            })
                        });
                        if let Ok(Some(absent)) = absent {
                            return Err(failure(absent));
                        }
                    }
                    return Err(failure(reads.screen(error)));
                }
            };
            Ok(GetNetworkAclOutput { acl })
        })
    }

    /// Reads a page of security groups, with an optional name filter.
    pub async fn list_security_groups(
        &self,
        ctx: &RequestContext,
        input: ListSecurityGroupsInput,
    ) -> Result<ListSecurityGroupsOutput, Failure<ListSecurityGroupsOutput>> {
        crate::wire::product::exit::finish!("network.ListSecurityGroups", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session
                .record_origin_input(&input, Some(&ListSecurityGroupsInput::default()));
            let mut reads = Reads::new(self, ctx).map_err(failure)?;
            let page = reads
                .page(LIST_GROUPS, &input.name, input.page, input.size)
                .await
                .map_err(failure)?;
            reads.sanitize_page(LIST_GROUPS, page).map_err(failure)
        })
    }

    /// Reads a security group by ID.
    pub async fn get_security_group(
        &self,
        ctx: &RequestContext,
        input: GetSecurityGroupInput,
    ) -> Result<GetSecurityGroupOutput, Failure<GetSecurityGroupOutput>> {
        crate::wire::product::exit::finish!("network.GetSecurityGroup", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            GET_GROUP
                .path("SecurityGroupID", &input.security_group_id)
                .map_err(failure)?;
            let mut reads = Reads::new(self, ctx).map_err(failure)?;
            let row = reads
                .decode(GET_GROUP, &[&input.security_group_id], |raw| {
                    decode_lenient(|| field(&objects(raw)?, "data"))
                })
                .await
                .map_err(failure)?;
            let security_group = reads.sanitize(GET_GROUP, row).map_err(failure)?;
            Ok(GetSecurityGroupOutput { security_group })
        })
    }

    /// Lists the rules in the selected security group.
    pub async fn list_security_group_rules(
        &self,
        ctx: &RequestContext,
        input: ListSecurityGroupRulesInput,
    ) -> Result<ListSecurityGroupRulesOutput, Failure<ListSecurityGroupRulesOutput>> {
        crate::wire::product::exit::finish!("network.ListSecurityGroupRules", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            LIST_RULES
                .path("SecurityGroupID", &input.security_group_id)
                .map_err(failure)?;
            let mut reads = Reads::new(self, ctx).map_err(failure)?;
            let rows = read_rules(&mut reads, &input.security_group_id)
                .await
                .map_err(failure)?;
            let items = reads
                .sanitize(LIST_RULES, rows.unwrap_or_default())
                .map_err(failure)?;
            Ok(List { items })
        })
    }

    pub(in crate::network) async fn guard_security_group(
        &self,
        ctx: &RequestContext,
        id: &str,
        options: Options<'_>,
        evidence: &mut Evidence,
    ) -> Result<(SecurityGroup, SourceSet), Error> {
        let mut reads = Reads::with_evidence(self, ctx, std::mem::take(evidence));
        let result = reads
            .guard_in(ctx, GET_GROUP, (&[id], &[]), &options, |raw, evidence| {
                let parsed = || {
                    let group: SecurityGroup = strict_field(&Fields::decode(raw)?, "data")?;
                    if group.id != id {
                        return Err(());
                    }
                    Ok(group)
                };
                let group = parsed().map_err(|()| evidence.screen_error(GET_GROUP.invalid()))?;
                super::wire::sanitize_output(GET_GROUP, group, evidence)
            })
            .await;
        *evidence = reads.into_evidence();
        result
    }

    pub(in crate::network) async fn guard_security_group_rules(
        &self,
        ctx: &RequestContext,
        id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(Vec<SecurityGroupRule>, SourceSet), Error> {
        let mut reads = Reads::with_evidence(self, ctx, std::mem::take(evidence));
        let options = Options::with_sources(sources);
        let result = reads
            .guard_in(ctx, LIST_RULES, (&[id], &[]), &options, |raw, evidence| {
                let parsed = || {
                    let rows: Vec<SecurityGroupRule> = strict_field(&Fields::decode(raw)?, "data")?;
                    if !unique_ids(
                        rows.iter().map(|rule| rule.id.as_str()),
                        PathIds::WithUnderscore,
                    ) {
                        return Err(());
                    }
                    Ok(rows)
                };
                let rows = parsed().map_err(|()| evidence.screen_error(LIST_RULES.invalid()))?;
                super::wire::sanitize_output(LIST_RULES, rows, evidence)
            })
            .await;
        *evidence = reads.into_evidence();
        result
    }

    /// Lists rules across the project's complete security group inventory.
    pub async fn list_all_security_group_rules(
        &self,
        ctx: &RequestContext,
        _: ListAllSecurityGroupRulesInput,
    ) -> Result<ListAllSecurityGroupRulesOutput, Failure<ListAllSecurityGroupRulesOutput>> {
        crate::wire::product::exit::finish!("network.ListAllSecurityGroupRules", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let ctx = ctx.child_with_deadline(
                self.session.clock().monotonic_now() + super::wire::walk_deadline(),
            );
            let mut reads = Reads::new(self, &ctx).map_err(failure)?;
            let (groups, sources) = reads
                .complete_in(
                    &ctx,
                    Walk {
                        read: LIST_GROUPS,
                        invalid_read: ALL_RULES,
                        path_ids: PathIds::Strict,
                        identity: |group: &SecurityGroup| &group.id,
                        validate: |_| Ok(()),
                    },
                    SourceSet::default(),
                    None,
                )
                .await
                .map_err(failure)?;
            let mut items = Vec::new();
            let mut retained = 0;
            for group in groups {
                if !reads.safe_identity(&group.id, PathIds::Strict) {
                    return Err(failure(reads.invalid(ALL_RULES)));
                }
                let rows = reads
                    .decode_with_sources(LIST_RULES, &[&group.id], &sources, |raw| {
                        parse_rules(raw, &group.id)
                    })
                    .await
                    .map_err(failure)?;
                let rows = rows
                    .filter(|rows| {
                        unique_ids(rows.iter().map(|rule| rule.id.as_str()), PathIds::Strict)
                    })
                    .ok_or_else(|| failure(reads.invalid(ALL_RULES)))?;
                reads
                    .append_bounded(ALL_RULES, &mut retained, &mut items, rows)
                    .map_err(failure)?;
            }
            let wire = List {
                items: items.iter().map(GoSecurityGroupRule).collect(),
            };
            reads
                .protected_output(ALL_RULES, &items, &wire)
                .map_err(failure)?;
            let items = reads.sanitize(ALL_RULES, items).map_err(failure)?;
            Ok(List { items })
        })
    }
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
async fn read_rules(
    reads: &mut Reads<'_>,
    id: &str,
) -> Result<Option<Vec<SecurityGroupRule>>, Error> {
    reads
        .decode(LIST_RULES, &[id], |raw| parse_rules(raw, id))
        .await
}

fn parse_rules(raw: &str, id: &str) -> Result<Option<Vec<SecurityGroupRule>>, ()> {
    let mut rows: Option<Vec<SecurityGroupRule>> =
        decode_lenient(|| field(&objects(raw)?, "data"))?;
    if let Some(rows) = &mut rows {
        for rule in rows {
            rule.security_group_id = id.to_owned();
        }
    }
    Ok(rows)
}

pub(super) fn parse_acl(raw: &str, id: &str) -> Result<Option<NetworkAcl>, ()> {
    let Ok(envelope) = objects(raw) else {
        return Ok(None);
    };
    let Ok(acl): Result<NetworkAcl, ()> = field(&envelope, "data") else {
        return Ok(None);
    };
    let Some(data) = envelope.get("data") else {
        return Ok(None);
    };
    let fields = objects(data.get())?;
    let required = [
        "uuid",
        "status",
        "defaultAcl",
        "interfaceNetworkUuid",
        "subnetAssociationList",
        "aclPolicyRules",
    ];
    if required
        .iter()
        .any(|&key| fields.get(key).is_none_or(|value| value.get() == "null"))
        || acl.uuid != id
        || acl.status.is_empty()
        || acl.vpc_id.is_empty()
        || !unique_ids(acl.subnet_ids.iter().map(String::as_str), PathIds::Strict)
    {
        return Ok(None);
    }
    Ok(Some(acl))
}

fn unique_ids<'a>(mut ids: impl Iterator<Item = &'a str>, charset: PathIds) -> bool {
    let mut seen = HashSet::new();
    ids.all(|id| charset.allows(id) && seen.insert(id))
}

const EXPOSURE: &str = "floatingip.Exposure";

pub(crate) struct SecurityGroupExposure {
    pub(crate) group: Box<RawValue>,
    pub(crate) rules: Vec<Box<RawValue>>,
}

pub(crate) async fn read_security_group_exposure_with_sources(
    session: &Session,
    ctx: &RequestContext,
    id: &str,
    evidence: &mut Evidence,
    attempt_check: Option<AttemptCheck<'_>>,
    max_rules: usize,
    sources: &SourceSet,
) -> Result<(SecurityGroupExposure, SourceSet), Box<Error>> {
    read_exposure(
        &mut RawRead {
            session,
            ctx,
            evidence,
            project: None,
            gate: None,
        },
        id,
        attempt_check,
        max_rules,
        sources,
    )
    .await
}

async fn read_exposure(
    read: &mut RawRead<'_>,
    id: &str,
    attempt_check: Option<AttemptCheck<'_>>,
    max_rules: usize,
    sources: &SourceSet,
) -> Result<(SecurityGroupExposure, SourceSet), Box<Error>> {
    let scope = read.evidence.guard_reads();
    let group_read = GET_GROUP.with_operation(EXPOSURE);
    let group = read
        .response(
            group_read,
            &[id],
            &[],
            &Options {
                attempt_check,
                ..source_options(sources)
            },
        )
        .await
        .map_err(Box::new)?;
    let (group, proof) =
        decode_exposure_source(&group, group_read, read.evidence, |raw, evidence| {
            exposure_group(raw, id, evidence)
        })?;
    let mut sources = sources.clone();
    sources.extend(&proof);
    let rules_read = LIST_RULES.with_operation(EXPOSURE);
    let rules = read
        .response(
            rules_read,
            &[id],
            &[],
            &Options {
                attempt_check,
                ..source_options(&sources)
            },
        )
        .await
        .map_err(Box::new)?;
    drop(scope);
    let (rules, proof) =
        decode_exposure_source(&rules, rules_read, read.evidence, |raw, evidence| {
            exposure_rules(raw, max_rules, evidence)
        })?;
    sources.extend(&proof);
    Ok((SecurityGroupExposure { group, rules }, sources))
}

fn decode_exposure_source<T: PublicOutput + serde::Serialize>(
    response: &Response,
    read: Read,
    evidence: &mut Evidence,
    decode: impl FnOnce(&str, &Evidence) -> Result<T, Box<Error>>,
) -> Result<(T, SourceSet), Box<Error>> {
    let guarded = response.decode_source(evidence, |body| {
        let text = read_text(body, read, evidence).map_err(Box::new)?;
        decode(&text, evidence)
    })?;
    let sources = guarded.sources()?.clone();
    let value = guarded.into_checked(evidence)?;
    Ok((value, sources))
}

fn exposure_group(raw: &str, id: &str, evidence: &Evidence) -> Result<Box<RawValue>, Box<Error>> {
    let invalid = |()| exposure_invalid(evidence);
    let group = checked_data(raw, evidence).map_err(invalid)?;
    let fields = objects(group.get()).map_err(invalid)?;
    let group_id = exact_raw(&fields, "id")
        .and_then(|raw| serde_json::from_str::<String>(raw.get()).map_err(|_| ()))
        .map_err(invalid)?;
    if group_id != id || !PathIds::Strict.allows(&group_id) || evidence.id_reflects(&group_id) {
        return Err(invalid(()));
    }
    Ok(group.to_owned())
}

fn exposure_rules(
    raw: &str,
    max_rules: usize,
    evidence: &Evidence,
) -> Result<Vec<Box<RawValue>>, Box<Error>> {
    use serde::de::DeserializeSeed;

    let invalid = |()| exposure_invalid(evidence);
    let fields = objects(raw).map_err(invalid)?;
    let rules = exact_raw(&fields, "data").map_err(invalid)?;
    let mut decoder = serde_json::Deserializer::from_str(rules.get());
    let decoded = BoundedRules(max_rules)
        .deserialize(&mut decoder)
        .map_err(|_| invalid(()))?;
    if exposure_reflects(raw, evidence) || decoded.iter().any(|row| !row.get().starts_with('{')) {
        return Err(invalid(()));
    }
    Ok(decoded)
}

struct BoundedRules(usize);

impl<'de> serde::de::DeserializeSeed<'de> for BoundedRules {
    type Value = Vec<Box<RawValue>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct Visitor(usize);
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Vec<Box<RawValue>>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a bounded array of rules")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> Result<Self::Value, A::Error> {
                let mut rules = Vec::new();
                while let Some(rule) = sequence.next_element::<&RawValue>()? {
                    if rules.len() == self.0 {
                        return Err(serde::de::Error::custom("too many rules"));
                    }
                    rules.push(rule.to_owned());
                }
                Ok(rules)
            }
        }
        deserializer.deserialize_seq(Visitor(self.0))
    }
}

fn exposure_reflects(raw: &str, evidence: &Evidence) -> bool {
    !evidence.go_peer_body_screen(raw.as_bytes()).is_clean()
}

fn checked_data<'a>(text: &'a str, evidence: &Evidence) -> Result<&'a RawValue, ()> {
    if exposure_reflects(text, evidence) {
        return Err(());
    }
    let document = objects(text)?;
    exact_raw(&document, "data")
}

fn exact_raw<'a>(fields: &BTreeMap<String, &'a RawValue>, field: &str) -> Result<&'a RawValue, ()> {
    if fields
        .keys()
        .any(|key| key != field && strict_json::field_matches(key, field))
    {
        return Err(());
    }
    fields.get(field).copied().ok_or(())
}

pub(crate) fn exposure_invalid(evidence: &Evidence) -> Box<Error> {
    Box::new(
        Error::from_api(ApiError::without_fallback(
            EXPOSURE,
            None,
            SafeText::new("InvalidResponse", &[]),
            SafeText::new("invalid floating IP response; body withheld", &[]),
            false,
        ))
        .screen_api(&|text| evidence.text_reflects(text)),
    )
}

#[cfg(test)]
mod rule_tests {
    use super::*;
    use crate::testing::Server;
    use serde::de::DeserializeSeed;

    use super::super::tests::{client_with_token, reply};

    #[test]
    fn refuses_at_rule_cap_before_decoding_malformed_tail() {
        let input = format!("[{},{{", vec!["{}"; 4097].join(","));
        let mut decoder = serde_json::Deserializer::from_str(&input);
        let error = BoundedRules(4096).deserialize(&mut decoder).unwrap_err();
        assert!(error.to_string().contains("too many rules"));
    }

    #[tokio::test]
    async fn rule_aggregate_screens_the_complete_go_wire_projection() {
        for (token, refused) in [
            (r#"Items":[{"id":"rule-1","securityGroupId"#, true),
            (r#"CreatedAt":"","Description":"safe"#, false),
        ] {
            let server = Server::start(vec![
                reply(
                    "200 OK",
                    r#"{"listData":[{"id":"sg-1"}],"page":1,"pageSize":1,"totalPage":1,"totalItem":1}"#,
                ),
                reply(
                    "200 OK",
                    r#"{"data":[{"id":"rule-1","description":"safe"}]}"#,
                ),
            ]);
            let (ctx, _) = RequestContext::new();
            let result = client_with_token(&server, token)
                .list_all_security_group_rules(&ctx, ListAllSecurityGroupRulesInput::default())
                .await;
            if refused {
                let Err(error) = result else {
                    panic!("aggregate admitted a reflected credential")
                };
                assert!(error.partial().is_none());
                assert!(
                    error
                        .error()
                        .api_error()
                        .is_some_and(|error| error.code() == "InvalidResponse")
                );
            } else {
                assert!(
                    result.is_ok(),
                    "aggregate screened a field order Go does not use"
                );
            }
            assert_eq!(server.requests(), 2);
        }
    }
}
