use std::net::IpAddr;

use http::{Method, StatusCode};
use serde::Serialize;
use serde_json::json;

use crate::model::wire::model;
use crate::wire::product::{
    absence::AbsenceRoute,
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
};
use crate::{Error, ErrorClass, Failure, RequestContext};

use super::mutations::{
    Mutation, advise, check_input, create_id, error_description, input_error, not_sent, path_id,
    retain, screen, sent, settlement, typed_error,
};
use super::{Client, SecurityGroup, SecurityGroupRule, inventory::source_options};

const CREATE_GROUP: Mutation = Mutation::new(
    "network.CreateSecurityGroup",
    "v2/{}/secgroups",
    Method::POST,
    &[StatusCode::CREATED],
);
const UPDATE_GROUP: Mutation = Mutation::new(
    "network.UpdateSecurityGroup",
    "v2/{}/secgroups/{}",
    Method::PUT,
    &[StatusCode::OK],
)
.repeatable();
const DELETE_GROUP: Mutation = Mutation::new(
    "network.DeleteSecurityGroup",
    "v2/{}/secgroups/{}",
    Method::DELETE,
    &[StatusCode::NO_CONTENT],
)
.repeatable();
pub(super) const CREATE_RULE: Mutation = Mutation::new(
    "network.CreateSecurityGroupRule",
    "v2/{}/secgroups/{}/secgroupRules",
    Method::POST,
    &[StatusCode::CREATED],
);
const DELETE_RULE: Mutation = Mutation::new(
    "network.DeleteSecurityGroupRule",
    "v2/{}/secgroups/{}/secgroupRules/{}",
    Method::DELETE,
    &[StatusCode::NO_CONTENT],
)
.repeatable();
const GROUP_RECOVERY: &str =
    "list security groups and match the name exactly before creating it again";
const RULE_RECOVERY: &str = "list the group's rules before creating it again";

/// Names and describes a security group to create.
#[derive(Clone)]
pub struct CreateSecurityGroupInput {
    /// Display name.
    pub name: String,
    /// Description to store.
    pub description: String,
    /// Return the create response without checking for ACTIVE.
    pub no_wait: bool,
}

impl CreateSecurityGroupInput {
    /// Names the new group.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            no_wait: false,
        }
    }
}

/// The created group.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CreateSecurityGroupOutput {
    /// The last observed group state.
    pub security_group: SecurityGroup,
}

/// Changes selected fields of an existing security group.
#[derive(Clone)]
pub struct UpdateSecurityGroupInput {
    /// Group identifier.
    pub security_group_id: String,
    /// Replacement name, if supplied.
    pub name: Option<String>,
    /// Replacement description, if supplied.
    pub description: Option<String>,
}

impl UpdateSecurityGroupInput {
    /// Selects the group to update.
    pub fn new(security_group_id: impl Into<String>) -> Self {
        Self {
            security_group_id: security_group_id.into(),
            name: None,
            description: None,
        }
    }
}

/// The group after an update.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct UpdateSecurityGroupOutput {
    /// Confirmed group, or submitted fields if confirmation failed.
    pub security_group: SecurityGroup,
}

super::route_inventory::required_id_input!(
    /// Selects an unused security group for deletion.
    DeleteSecurityGroupInput,
    security_group_id
);

/// Confirms that the service accepted the group deletion.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct DeleteSecurityGroupOutput {}

/// Defines a new security group rule.
#[derive(Clone)]
pub struct CreateSecurityGroupRuleInput {
    /// Group identifier.
    pub security_group_id: String,
    /// Traffic direction, `ingress` or `egress`.
    pub direction: String,
    /// Protocol to match.
    pub protocol: String,
    /// CIDR prefix to match.
    pub remote_ip_prefix: String,
    /// Address family. An empty value infers it from the prefix.
    pub ether_type: String,
    /// First port in the range.
    pub port_range_min: i64,
    /// Last port. Zero copies the first port.
    pub port_range_max: i64,
    /// Rule description.
    pub description: String,
}

impl CreateSecurityGroupRuleInput {
    /// Sets the group, direction, protocol and CIDR.
    pub fn new(
        security_group_id: impl Into<String>,
        direction: impl Into<String>,
        protocol: impl Into<String>,
        remote_ip_prefix: impl Into<String>,
    ) -> Self {
        Self {
            security_group_id: security_group_id.into(),
            direction: direction.into(),
            protocol: protocol.into(),
            remote_ip_prefix: remote_ip_prefix.into(),
            ether_type: String::new(),
            port_range_min: 0,
            port_range_max: 0,
            description: String::new(),
        }
    }
}

/// The created security group rule.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CreateSecurityGroupRuleOutput {
    /// Rule identifier and submitted properties.
    pub security_group_rule: SecurityGroupRule,
}

/// Selects a rule for deletion within its parent group.
#[derive(Clone)]
pub struct DeleteSecurityGroupRuleInput {
    /// Group identifier.
    pub security_group_id: String,
    /// Rule identifier.
    pub security_group_rule_id: String,
}

impl DeleteSecurityGroupRuleInput {
    /// Sets both identifiers required for the deletion.
    pub fn new(
        security_group_id: impl Into<String>,
        security_group_rule_id: impl Into<String>,
    ) -> Self {
        Self {
            security_group_id: security_group_id.into(),
            security_group_rule_id: security_group_rule_id.into(),
        }
    }
}

/// Confirms that the service accepted the rule deletion.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct DeleteSecurityGroupRuleOutput {}

/// The selected group belongs to the project system.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SystemSecurityGroup;

/// The selected group is still in use.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SecurityGroupInUse;

model! {
    @ private; struct CreatedGroup {
        numeric_id: i64 => "id", "id";
        uuid: String => "uuid", "uuid";
        name: String => "secgroupName", "secgroupName";
    }
}

model! {
    @ private; struct CreatedRule {
        uuid: String => "uuid", "uuid";
        group_uuid: String => "secgroupUuid", "secgroupUuid";
        rule_id: i64 => "ruleId", "ruleId";
    }
}

#[expect(
    clippy::result_large_err,
    reason = "SDK failures are returned by value"
)]
impl Client {
    /// Creates a group and, unless skipped, waits for ACTIVE.
    pub async fn create_security_group(
        &self,
        ctx: &RequestContext,
        input: CreateSecurityGroupInput,
    ) -> Result<CreateSecurityGroupOutput, Failure<CreateSecurityGroupOutput>> {
        crate::wire::product::exit::finish!("network.CreateSecurityGroup", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; name, description, no_wait);
            let op = &CREATE_GROUP;
            let mut evidence = self
                .request_evidence_from(ctx, Evidence::for_write())
                .map_err(not_sent)?;
            let body = json!({"name": input.name, "description": input.description});
            check_input(op.id, &evidence, &[("Name", &input.name)], &[], Some(&body))
                .map_err(not_sent)?;
            let raw = self
                .mutate_using_sources(
                    ctx,
                    op,
                    (&[], Some(&body)),
                    &SourceSet::default(),
                    &mut evidence,
                )
                .await
                .map_err(|failure| advise(failure, op.id, GROUP_RECOVERY, &evidence))?;
            let row: CreatedGroup = op
                .decode(&raw, &evidence)
                .map_err(|error| advise(sent(error), op.id, GROUP_RECOVERY, &evidence))?;
            create_id(op, &row.uuid, !input.no_wait, "create response had no id; the group may exist, list security groups and match the name exactly before creating it again", &evidence).map_err(sent)?;
            let acknowledged =
                super::mutations::bind_acknowledgement(op, &raw, &row.uuid, &mut evidence)
                    .map_err(sent)?;
            let group = SecurityGroup {
                id: row.uuid,
                name: row.name,
                description: input.description,
                ..Default::default()
            };
            let mut latest = (group, SourceSet::default());
            let result = if input.no_wait {
                Ok(())
            } else {
                self.wait_for_active(
                    ctx,
                    (
                        &acknowledged,
                        AbsenceRoute::in_project(
                            "network.GetSecurityGroup",
                            "GET",
                            "v2/{}/secgroups/{}",
                        ),
                    ),
                    &mut latest,
                    &mut evidence,
                    async |ctx, id, options, evidence| {
                        self.guard_security_group(ctx, id, options, evidence).await
                    },
                    |row| &row.status,
                )
                .await
            };
            let id = acknowledged
                .recheck(&evidence)
                .map_err(|error| sent(Error::new(ErrorClass::NotSettled).with_cause(*error)))?;
            let (group, proof) = latest;
            let output = decide_with_sources(&evidence, &proof, |_| {
                retain(group, &evidence)
                    .map(|security_group| CreateSecurityGroupOutput { security_group })
            });
            match result {
                Ok(()) => output
                    .map_err(|error| sent(*error))?
                    .ok_or_else(|| sent(op.invalid(&evidence))),
                Err(error) => Err(settlement(
                    op.id,
                    "security group",
                    id,
                    error,
                    output.ok().flatten(),
                    &evidence,
                )),
            }
        })
    }

    /// Sends one update and confirms the group by reading its detail.
    pub async fn update_security_group(
        &self,
        ctx: &RequestContext,
        input: UpdateSecurityGroupInput,
    ) -> Result<UpdateSecurityGroupOutput, Failure<UpdateSecurityGroupOutput>> {
        crate::wire::product::exit::finish!("network.UpdateSecurityGroup", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; security_group_id, name, description);
            let op = &UPDATE_GROUP;
            let id = input.security_group_id.as_str();
            path_id(op.id, "SecurityGroupID", id).map_err(not_sent)?;
            if input.name.is_none() && input.description.is_none() {
                return Err(not_sent(input_error(
                    op.id,
                    " requires at least one field to change",
                )));
            }
            let mut evidence = self
                .request_evidence_from(ctx, Evidence::for_write())
                .map_err(not_sent)?;
            check_input(
                op.id,
                &evidence,
                &[],
                &[id],
                Some(&json!([input.name, input.description])),
            )
            .map_err(not_sent)?;
            let (current, sources) = self
                .guard_security_group(
                    ctx,
                    id,
                    source_options(&SourceSet::default()),
                    &mut evidence,
                )
                .await
                .map_err(not_sent)?;
            decide_with_sources(&evidence, &sources, |_| {
                check_system(op.id, &current, &evidence)
            })
            .map_err(|error| not_sent(*error))?
            .map_err(not_sent)?;
            let name = input.name.unwrap_or(current.name);
            let description = input.description.unwrap_or(current.description);
            let body = json!({"name": name, "description": description});
            let _ = self
                .mutate_using_sources(ctx, op, (&[id], Some(&body)), &sources, &mut evidence)
                .await?;
            let confirmed = self
                .guard_security_group(ctx, id, source_options(&sources), &mut evidence)
                .await;
            match confirmed {
                Ok((group, proof)) => {
                    decide_with_sources(&evidence, &proof, |_| retain(group, &evidence))
                        .map_err(|error| sent(*error))?
                        .map(|security_group| UpdateSecurityGroupOutput { security_group })
                        .ok_or_else(|| sent(op.invalid(&evidence)))
                }
                Err(error) => {
                    let fallback = SecurityGroup {
                        id: id.to_owned(),
                        name,
                        description,
                        ..Default::default()
                    };
                    let partial = retain(fallback, &evidence)
                        .map(|security_group| UpdateSecurityGroupOutput { security_group });
                    Err(settlement(
                        op.id,
                        "security group",
                        id,
                        error,
                        partial,
                        &evidence,
                    ))
                }
            }
        })
    }

    /// Deletes a non-system security group after checking server membership.
    pub async fn delete_security_group(
        &self,
        ctx: &RequestContext,
        input: DeleteSecurityGroupInput,
    ) -> Result<DeleteSecurityGroupOutput, Failure<DeleteSecurityGroupOutput>> {
        crate::wire::product::exit::finish!("network.DeleteSecurityGroup", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; security_group_id);
            let op = &DELETE_GROUP;
            let id = input.security_group_id.as_str();
            path_id(op.id, "SecurityGroupID", id).map_err(not_sent)?;
            let mut evidence = self
                .request_evidence_from(ctx, Evidence::for_write())
                .map_err(not_sent)?;
            check_input(op.id, &evidence, &[], &[id], None).map_err(not_sent)?;
            let (group, mut sources) = self
                .guard_security_group(
                    ctx,
                    id,
                    source_options(&SourceSet::default()),
                    &mut evidence,
                )
                .await
                .map_err(not_sent)?;
            decide_with_sources(&evidence, &sources, |_| {
                check_system(op.id, &group, &evidence)
            })
            .map_err(|error| not_sent(*error))?
            .map_err(not_sent)?;
            let (servers, proof) = self
                .guard_servers_by_security_group(ctx, id, source_options(&sources), &mut evidence)
                .await
                .map_err(not_sent)?;
            sources.extend(&proof);
            let count = decide_with_sources(&evidence, &sources, |_| servers.items.len())
                .map_err(|error| not_sent(*error))?;
            if count != 0 {
                let message = format!(
                    "network: security group in use: {}: security group has {count} server(s) attached",
                    op.id
                );
                return Err(not_sent(
                    typed_error(ErrorClass::Api, "SecurityGroupInUse", &message, &evidence)
                        .with_detail(SecurityGroupInUse),
                ));
            }
            let result = self
                .mutate_using_sources(ctx, op, (&[id], None), &sources, &mut evidence)
                .await;
            let _ = result.map_err(|failure| {
                let (error, partial, dispatch) = failure.into_parts();
                let error = if error.api_error().is_some_and(|api| {
                    crate::go_text::go_lower(api.message()).contains("securitygroupinuse")
                }) {
                    let message = format!(
                        "network: security group in use: {}",
                        error_description(&error)
                    );
                    typed_error(ErrorClass::Api, "SecurityGroupInUse", &message, &evidence)
                        .with_detail(SecurityGroupInUse)
                        .with_cause(error)
                } else {
                    error
                };
                Failure::new(screen(error, &evidence), partial, dispatch)
            })?;
            Ok(DeleteSecurityGroupOutput {})
        })
    }

    /// Creates a CIDR-based rule for the selected group.
    pub async fn create_security_group_rule(
        &self,
        ctx: &RequestContext,
        input: CreateSecurityGroupRuleInput,
    ) -> Result<CreateSecurityGroupRuleOutput, Failure<CreateSecurityGroupRuleOutput>> {
        crate::wire::product::exit::finish!("network.CreateSecurityGroupRule", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; security_group_id, direction, protocol, remote_ip_prefix, ether_type, port_range_min, port_range_max, description);
            let op = &CREATE_RULE;
            let mut evidence = self
                .request_evidence_from(ctx, Evidence::for_write())
                .map_err(not_sent)?;
            let id = input.security_group_id.as_str();
            check_input(
                op.id,
                &evidence,
                &[
                    ("SecurityGroupID", id),
                    ("Direction", &input.direction),
                    ("Protocol", &input.protocol),
                    ("RemoteIPPrefix", &input.remote_ip_prefix),
                ],
                &[id],
                None,
            )
            .map_err(not_sent)?;
            path_id(op.id, "SecurityGroupID", id).map_err(not_sent)?;
            let (ether_type, port_max) = rule_shape(&input).map_err(not_sent)?;
            let body = json!({"securityGroupId": id, "direction": input.direction, "etherType": ether_type, "protocol": input.protocol,
            "portRangeMin": input.port_range_min, "portRangeMax": port_max, "remoteIpPrefix": input.remote_ip_prefix, "description": input.description});
            let raw = self
                .mutate_vserver(ctx, op, &[id], Some(&body), &mut evidence)
                .await
                .map_err(|failure| advise(failure, op.id, RULE_RECOVERY, &evidence))?;
            let row: CreatedRule = op
                .decode(&raw, &evidence)
                .map_err(|error| advise(sent(error), op.id, RULE_RECOVERY, &evidence))?;
            create_id(op, &row.uuid, false, "create response had no id; the rule may exist, list the group's rules before creating it again", &evidence).map_err(sent)?;
            super::mutations::bind_acknowledgement(op, &raw, &row.uuid, &mut evidence)
                .map_err(sent)?;
            if evidence.id_reflects(&row.group_uuid) {
                return Err(sent(op.invalid(&evidence)));
            }
            let rule = SecurityGroupRule {
                id: row.uuid,
                security_group_id: input.security_group_id,
                direction: input.direction,
                ether_type: ether_type.to_owned(),
                protocol: input.protocol,
                port_range_min: input.port_range_min,
                port_range_max: port_max,
                remote_ip_prefix: input.remote_ip_prefix,
                description: input.description,
                ..Default::default()
            };
            retain(rule, &evidence)
                .map(|security_group_rule| CreateSecurityGroupRuleOutput {
                    security_group_rule,
                })
                .ok_or_else(|| sent(op.invalid(&evidence)))
        })
    }

    /// Deletes a rule only after finding it in the selected group.
    pub async fn delete_security_group_rule(
        &self,
        ctx: &RequestContext,
        input: DeleteSecurityGroupRuleInput,
    ) -> Result<DeleteSecurityGroupRuleOutput, Failure<DeleteSecurityGroupRuleOutput>> {
        crate::wire::product::exit::finish!("network.DeleteSecurityGroupRule", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; security_group_id, security_group_rule_id);
            let op = &DELETE_RULE;
            let (group, rule) = (
                input.security_group_id.as_str(),
                input.security_group_rule_id.as_str(),
            );
            path_id(op.id, "SecurityGroupID", group).map_err(not_sent)?;
            path_id(op.id, "SecurityGroupRuleID", rule).map_err(not_sent)?;
            let mut evidence = self
                .request_evidence_from(ctx, Evidence::for_write())
                .map_err(not_sent)?;
            check_input(op.id, &evidence, &[], &[group, rule], None).map_err(not_sent)?;
            let (rules, sources) = self
                .guard_security_group_rules(ctx, group, &SourceSet::default(), &mut evidence)
                .await
                .map_err(not_sent)?;
            if decide_with_sources(&evidence, &sources, |_| {
                rules.iter().all(|row| row.id != rule)
            })
            .map_err(|error| not_sent(*error))?
            {
                let message = format!(
                    "vngcloud: resource not found: {}: security group does not contain the requested rule",
                    op.id
                );
                return Err(not_sent(typed_error(
                    ErrorClass::NotFound,
                    "NotFound",
                    &message,
                    &evidence,
                )));
            }
            let _ = self
                .mutate_using_sources(ctx, op, (&[group, rule], None), &sources, &mut evidence)
                .await?;
            Ok(DeleteSecurityGroupRuleOutput {})
        })
    }
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn check_system(op: &str, group: &SecurityGroup, evidence: &Evidence) -> Result<(), Error> {
    if group.system || group.is_system {
        let message =
            format!("network: system security group: {op}: security group is a system group");
        return Err(
            typed_error(ErrorClass::Api, "SystemSecurityGroup", &message, evidence)
                .with_detail(SystemSecurityGroup),
        );
    }
    Ok(())
}

pub(crate) fn prefix(value: &str) -> Option<(IpAddr, u8)> {
    let (address, bits) = value.split_once('/')?;
    let address = address.parse::<IpAddr>().ok()?;
    if bits.is_empty()
        || !bits.bytes().all(|byte| byte.is_ascii_digit())
        || (bits.len() > 1 && bits.starts_with('0'))
    {
        return None;
    }
    let bits = bits.parse::<u8>().ok()?;
    (bits <= if address.is_ipv4() { 32 } else { 128 }).then_some((address, bits))
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn rule_shape(input: &CreateSecurityGroupRuleInput) -> Result<(&'static str, i64), Error> {
    let invalid = |message| input_error(CREATE_RULE.id, message);
    if !matches!(input.direction.as_str(), "ingress" | "egress") {
        return Err(invalid(
            ": Direction must be exactly \"ingress\" or \"egress\"",
        ));
    }
    let (address, _) = prefix(&input.remote_ip_prefix).ok_or_else(|| {
        invalid(": RemoteIPPrefix must be a CIDR prefix such as 203.0.113.0/24 or 2001:db8::/32")
    })?;
    let family = if address.is_ipv4() { "IPv4" } else { "IPv6" };
    if !input.ether_type.is_empty() && input.ether_type != family {
        return Err(invalid(
            ": EtherType does not match RemoteIPPrefix's family",
        ));
    }
    let min = input.port_range_min;
    let max = input.port_range_max;
    if !(0..=65535).contains(&min) {
        return Err(invalid(": PortRangeMin must be 0 to 65535"));
    }
    if !(0..=65535).contains(&max) {
        return Err(invalid(": PortRangeMax must be 0 to 65535"));
    }
    let port_max = if max == 0 { min } else { max };
    if min > port_max {
        return Err(invalid(": PortRangeMin is above PortRangeMax"));
    }
    if crate::go_text::go_equal_fold(&input.protocol, "icmp") && (min != 0 || max != 0) {
        return Err(invalid(
            ": Protocol icmp takes no port range; leave PortRangeMin and PortRangeMax at 0, an icmp rule covers all ICMP types and codes",
        ));
    }
    if min == 0
        && ["tcp", "udp"]
            .iter()
            .any(|proto| crate::go_text::go_equal_fold(&input.protocol, proto))
    {
        return Err(invalid(
            ": Protocol requires PortRangeMin at least 1; write \"all ports\" as PortRangeMin 1, PortRangeMax 65535",
        ));
    }
    Ok((family, port_max))
}

crate::wire::product::output::public_fields!(DeleteSecurityGroupOutput {});
crate::wire::product::output::public_fields!(DeleteSecurityGroupRuleOutput {});

crate::wire::product::output::public_fields!(CreateSecurityGroupOutput { security_group });

crate::wire::product::output::public_fields!(UpdateSecurityGroupOutput { security_group });

crate::wire::product::output::public_fields!(CreateSecurityGroupRuleOutput {
    security_group_rule
});

crate::error::debug_record!(CreateSecurityGroupInput {
    name,
    description,
    no_wait
});
crate::error::debug_record!(UpdateSecurityGroupInput {
    security_group_id,
    name,
    description
});
crate::error::debug_record!(CreateSecurityGroupRuleInput {
    security_group_id,
    direction,
    protocol,
    remote_ip_prefix,
    ether_type,
    port_range_min,
    port_range_max,
    description
});
crate::error::debug_record!(DeleteSecurityGroupRuleInput {
    security_group_id,
    security_group_rule_id
});
crate::error::debug_record!(SystemSecurityGroup unit);
crate::error::debug_record!(SecurityGroupInUse unit);
