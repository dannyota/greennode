use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use regex_lite::Regex;
use serde::Serialize;
use serde_json::value::RawValue;

use super::wire::{self, Wire};
use super::writes::{
    check_cached_actions, confirmed_identity, guard_failed, guard_refusal, keep_actions_check,
    not_sent, take_source,
};
use super::{
    Action, Api, Client, LIST_CAP, OBJECT_CAP, Operation, Policy, PolicySummary, WriteError,
    read_operation,
};
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet, decide_with_sources},
    output::PublicOutput,
};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Failure, RequestContext};

const ACCOUNT_POLICIES: &str = "policies-api/v1/user-attachments/service-accounts/{}/policies";
const ACTIONS: &str = "policies-api/v1/actions";
const POLICY: &str = "policies-api/v1/policies/{}";

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct AttachmentPage {
    #[serde(rename = "data")]
    items: Option<Vec<PolicySummary>>,
    total_items: Option<i64>,
    total_pages: Option<i64>,
}

impl Wire for AttachmentPage {
    const SHAPE: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "data",
            shape: Vec::<PolicySummary>::SHAPE,
        },
        ShapeField {
            name: "totalItems",
            shape: Shape::Any,
        },
        ShapeField {
            name: "totalPages",
            shape: Shape::Any,
        },
    ]);

    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        let fields: BTreeMap<String, &RawValue> =
            serde_json::from_str::<Option<_>>(raw.get())?.unwrap_or_default();
        Ok(Self {
            items: optional_field(&fields, "data")?,
            total_items: optional_field(&fields, "totalItems")?,
            total_pages: optional_field(&fields, "totalPages")?,
        })
    }

    fn scan_operands(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        self.items.scan_operands(scan, identifier)
    }
}

#[derive(Default, Serialize)]
struct WriteActions {
    actions: Vec<Action>,
    names: Option<Vec<String>>,
}

impl Wire for WriteActions {
    const SHAPE: Shape<'static> = Vec::<Action>::SHAPE;

    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        let actions = Vec::<Action>::decode(raw)?;
        let names = write_action_names(&actions).filter(|names| !names.is_empty());
        Ok(Self { actions, names })
    }

    fn validate_source(
        &self,
        operation: &Operation,
        evidence: &Evidence,
    ) -> Result<(), Box<crate::Error>> {
        let unsafe_text = if operation.sensitive {
            "iam: iam.ListActions: unsafe action list"
        } else {
            "iam: iam.ListActions: unsafe guard response"
        };
        require_safe::<()>(&self.actions, unsafe_text, evidence)
            .map_err(|failure| Box::new(failure.into_parts().0))?;
        let names = self.names.as_ref().ok_or_else(|| {
            Box::new(
                guard_refusal::<()>(
                    "iam: guard: refused: the account's IAM action list names no write action",
                    None,
                )
                .into_parts()
                .0,
            )
        })?;
        let derived_text = if operation.sensitive {
            "iam: iam.ListActions: unsafe cached guard response"
        } else {
            unsafe_text
        };
        require_safe::<()>(names, derived_text, evidence)
            .map_err(|failure| Box::new(failure.into_parts().0))
    }

    fn scan_operands(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        self.actions.scan_operands(scan, identifier) || self.names.public_reflects(scan, false)
    }
}

pub(super) fn optional_field<T: Wire>(
    fields: &BTreeMap<String, &RawValue>,
    key: &str,
) -> Result<Option<T>, serde_json::Error> {
    wire::field(fields, key)
        .map(Option::<T>::decode)
        .transpose()
        .map(Option::flatten)
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
impl Client {
    pub(super) async fn guard_service_account<O>(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        id: &str,
        sources: &mut SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(), Failure<O>> {
        let (caller, caller_source) = self.classified_caller_source(ctx, op, evidence).await?;
        if matches!(caller.user_type.as_str(), "user-sa" | "service-sa") {
            return Err(decide_with_sources(evidence, &caller_source, |_| {
                guard_refusal(
                    &format!(
                        "iam: refused: target is the caller: {op}: the caller is a service account"
                    ),
                    Some(WriteError::SelfChange),
                )
            })
            .unwrap_or_else(|error| not_sent(*error)));
        }
        sources.extend(&caller_source);
        let (actions, action_source) = self
            .write_action_source(ctx, true, &caller_source, evidence)
            .await?;
        sources.extend(&action_source);
        let page: Guarded<AttachmentPage> = self
            .fetch_source(
                ctx,
                Api::Policies,
                &guard_read(op, ACCOUNT_POLICIES, LIST_CAP),
                (
                    &[("ServiceAccountID", id)],
                    &[("pageNumber", "0"), ("pageSize", "10000")],
                ),
                sources,
                evidence,
            )
            .await
            .map_err(guard_failed)?;
        let (page, page_source) = take_source(page, evidence)?;
        let ids = checked_policy_ids(page, op, evidence)?;
        sources.extend(&page_source);
        let mut seen = HashSet::new();
        for policy_id in ids.iter().filter(|id| seen.insert(id.as_str())) {
            if evidence.id_reflects(policy_id) {
                return Err(guard_refusal("IAM policy identity withheld", None));
            }
            let policy = self
                .fetch_source(
                    ctx,
                    Api::Policies,
                    &guard_read("iam.GetPolicy", POLICY, OBJECT_CAP),
                    (&[("PolicyID", policy_id)], &[]),
                    sources,
                    evidence,
                )
                .await
                .map_err(guard_failed)?;
            let (policy, policy_source): (Policy, _) = take_source(policy, evidence)?;
            check_guard_policy(&policy, policy_id, evidence)?;
            sources.extend(&policy_source);
            if policy_has_write_actions(&policy, &actions) {
                return Err(decide_with_sources(evidence, sources, |decision| {
                    super::writes::decided_refusal(
                        decision,
                        super::writes::ProofRefusal::Privileged,
                        &format!("iam: refused: target is protected: {op}: the service account has a privileged policy attached"),
                    )
                }).unwrap_or_else(|error| not_sent(*error)));
            }
        }
        if evidence.id_reflects(id) {
            return Err(guard_failed(super::invalid_input(
                "IAM request operand withheld".into(),
            )));
        }
        Ok(())
    }

    pub(super) async fn guard_write_actions<O>(
        &self,
        ctx: &RequestContext,
        sensitive: bool,
        evidence: &mut Evidence,
    ) -> Result<Vec<String>, Failure<O>> {
        self.load_write_actions(ctx, sensitive, true, &SourceSet::default(), evidence)
            .await
            .map(|(actions, _)| actions)
    }

    pub(super) async fn write_action_source<O>(
        &self,
        ctx: &RequestContext,
        sensitive: bool,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(Vec<String>, SourceSet), Failure<O>> {
        self.load_write_actions(ctx, sensitive, false, sources, evidence)
            .await
    }

    async fn load_write_actions<O>(
        &self,
        ctx: &RequestContext,
        sensitive: bool,
        legacy: bool,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(Vec<String>, SourceSet), Failure<O>> {
        let mut slot = self.lock_bounded(&self.guard.write_actions, ctx).await?;
        if let Some(cached) = slot.as_ref() {
            let (names, proof) = cached.get();
            check_cached_actions(names, evidence)?;
            let sources = if legacy {
                keep_actions_check(names, evidence).map_err(|error| not_sent(*error))?;
                SourceSet::default()
            } else {
                proof
                    .recheck(evidence)
                    .map_err(|_| super::writes::unsafe_cached("iam.ListActions"))?;
                proof.sources(evidence).map_err(|error| not_sent(*error))?
            };
            return Ok((names.clone(), sources));
        }
        let actions: Guarded<WriteActions> = self
            .fetch_source(
                ctx,
                Api::Policies,
                &Operation {
                    sensitive,
                    ..read_operation("iam.ListActions", ACTIONS, LIST_CAP, false)
                },
                (&[], &[("product", "iam")]),
                sources,
                evidence,
            )
            .await
            .map_err(guard_failed)?;
        let source = actions.sources().map_err(|error| not_sent(*error))?.clone();
        let cached = actions
            .try_map(evidence, |actions| {
                actions.names.ok_or_else(|| {
                    Box::new(crate::wire::product::operation::unsafe_guard_response(
                        "iam.ListActions",
                    ))
                })
            })
            .and_then(Guarded::into_cached)
            .map_err(|error| not_sent(*error))?;
        let (names, proof) = cached.get();
        if legacy {
            proof.retain(evidence).map_err(|error| not_sent(*error))?;
            keep_actions_check(names, evidence).map_err(|error| not_sent(*error))?;
        }
        let names = names.clone();
        *slot = Some(cached);
        Ok((names, source))
    }

    pub(super) async fn paged_policy_ids<O>(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        route: &'static str,
        id: (&str, &str),
        evidence: &mut Evidence,
    ) -> Result<Vec<String>, Failure<O>> {
        let page: AttachmentPage = self
            .fetch(
                ctx,
                Api::Policies,
                &guard_read(op, route, LIST_CAP),
                &[id],
                &[("pageNumber", "0"), ("pageSize", "10000")],
                evidence,
            )
            .await
            .map_err(guard_failed)?;
        checked_policy_ids(page, op, evidence)
    }

    pub(super) async fn policy_ids_are_privileged<O>(
        &self,
        ctx: &RequestContext,
        ids: Vec<String>,
        actions: &[String],
        seen: &mut HashMap<String, Policy>,
        evidence: &mut Evidence,
    ) -> Result<bool, Failure<O>> {
        for id in ids {
            if evidence.id_reflects(&id) {
                return Err(guard_refusal("IAM policy identity withheld", None));
            }
            let policy = match seen.entry(id) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let policy = self.fetch_guard_policy(ctx, entry.key(), evidence).await?;
                    entry.insert(policy)
                }
            };
            require_safe(policy, "iam: iam.GetPolicy: unsafe policy", evidence)?;
            if policy_has_write_actions(policy, actions) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn fetch_guard_policy<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<Policy, Failure<O>> {
        let policy: Policy = self
            .fetch(
                ctx,
                Api::Policies,
                &guard_read("iam.GetPolicy", POLICY, OBJECT_CAP),
                &[("PolicyID", id)],
                &[],
                evidence,
            )
            .await
            .map_err(guard_failed)?;
        confirmed_identity(
            &policy.id,
            id,
            "iam.GetPolicy: policy identity is unproven",
            evidence,
        )
        .map_err(guard_failed)?;
        Ok(policy)
    }
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
fn checked_policy_ids<O>(
    page: AttachmentPage,
    op: &str,
    evidence: &Evidence,
) -> Result<Vec<String>, Failure<O>> {
    let refuse = |reason| guard_refusal(&format!("iam: guard: {op}: {reason}"), None);
    let items = page
        .items
        .ok_or_else(|| refuse("attachment list response had no data field"))?;
    let total = page
        .total_items
        .ok_or_else(|| refuse("attachment list response had no totalItems field"))?;
    if usize::try_from(total) != Ok(items.len()) {
        return Err(refuse(
            "attachment list item count does not match totalItems",
        ));
    }
    if page.total_pages.is_some_and(|pages| pages > 1) {
        return Err(refuse("attachment list reports more than one page"));
    }
    require_safe(
        &(total, page.total_pages, &items),
        "iam: guard: policy attachments withheld",
        evidence,
    )?;
    Ok(items.into_iter().map(|item| item.id).collect())
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
fn check_guard_policy<O>(policy: &Policy, id: &str, evidence: &Evidence) -> Result<(), Failure<O>> {
    confirmed_identity(
        &policy.id,
        id,
        "iam.GetPolicy: policy identity is unproven",
        evidence,
    )
    .map_err(guard_failed)?;
    require_safe(policy, "iam: iam.GetPolicy: unsafe policy", evidence)
}

fn policy_has_write_actions(policy: &Policy, actions: &[String]) -> bool {
    policy.statements.is_empty()
        || policy.statements.iter().any(|statement| {
            let effect = &statement.effect;
            !crate::go_text::go_equal_fold(effect, "deny")
                && (!crate::go_text::go_equal_fold(effect, "allow")
                    || statement.actions.is_empty()
                    || statement
                        .actions
                        .iter()
                        .any(|pattern| matches_write_action(pattern, actions)))
        })
}

pub(super) fn guard_read(id: &'static str, route: &'static str, cap: usize) -> Operation {
    Operation {
        sensitive: true,
        ..read_operation(id, route, cap, false)
    }
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
pub(super) fn require_safe<O>(
    value: &impl Serialize,
    message: &str,
    evidence: &Evidence,
) -> Result<(), Failure<O>> {
    if serde_json::to_value(value).is_ok_and(|value| !evidence.output_reflects(&value)) {
        Ok(())
    } else {
        Err(guard_refusal(message, None))
    }
}

fn write_action_names(actions: &[Action]) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for action in actions {
        let raw = &action.action;
        if !raw.is_ascii() {
            return None;
        }
        let name = crate::go_text::go_lower(raw);
        let name = name.strip_prefix("iam:").unwrap_or(&name);
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return None;
        }
        if !matches!(action.label.as_str(), "List" | "Read" | "Tagging") {
            names.push(format!("iam:{name}"));
        }
    }
    Some(names)
}

fn matches_write_action(pattern: &str, actions: &[String]) -> bool {
    static VALID: LazyLock<Result<Regex, regex_lite::Error>> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9*]+(-[A-Za-z0-9*]+)*(:[A-Za-z0-9*]+)?$"));
    if VALID
        .as_ref()
        .map_or(true, |regex| !regex.is_match(pattern))
    {
        return true;
    }
    let pattern = crate::go_text::go_lower(pattern);
    if matches!(pattern.as_str(), "*" | "*:*" | "iam:*") {
        return true;
    }
    let pattern = format!("^{}$", pattern.replace('*', ".*"));
    Regex::new(&pattern).map_or(true, |regex| {
        actions.iter().any(|action| regex.is_match(action))
    })
}

#[cfg(test)]
mod folding_tests {
    use super::*;

    #[test]
    fn catalog_rejects_non_ascii_before_go_lowercase() {
        let action = |name: &str| {
            let mut action = Action::default();
            action.action = name.into();
            action.label = "Write".into();
            action
        };
        assert!(write_action_names(&[action("İAM:Create")]).is_none());
        assert!(write_action_names(&[action("Key")]).is_none());
        assert!(write_action_names(&[action("IAM:Create")]).is_some());
    }

    #[test]
    fn action_patterns_refuse_unrecognized_unicode() {
        let names = vec!["iam:create".into()];
        assert!(matches_write_action("İAM:*", &names));
        assert!(matches_write_action("iam:create", &names));
        assert!(!matches_write_action("iam:read", &names));
    }
}
