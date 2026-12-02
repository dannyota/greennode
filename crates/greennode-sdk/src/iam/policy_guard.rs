mod decode;

use decode::{AttachmentId, AttachmentPage, PolicyReplacement, UserGroup};
use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex_lite::Regex;
use serde::Serialize;
use serde_json::Value;

use super::groups::GroupAttachments;
use super::wire::{Screen, Wire};
use super::writes::{WriteError, confirmed_identity, guard_failed, guard_refusal, take_source};
use super::{
    Api, Client, GetCallerIdentityOutput, GroupSummary, LIST_CAP, OBJECT_CAP, Policy,
    PolicySummary, Statement, read_operation,
};
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
    options::PathIds,
};
use crate::{Failure, RequestContext};

pub(super) const POLICY: &str = "policies-api/v1/policies/{}";
const ACTIONS: &str = "iam.ListActions";
const GET_POLICY: &str = "iam.GetPolicy";

pub(super) struct Guard<'a> {
    client: &'a Client,
    ctx: &'a RequestContext,
    op: &'static str,
    evidence: &'a mut Evidence,
    caller: GetCallerIdentityOutput,
    actions: Vec<String>,
    policies: BTreeMap<String, (Policy, SourceSet)>,
    sources: SourceSet,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Protection {
    None,
    Privileged,
    Caller,
}

pub(super) struct Attachments {
    groups: AttachmentList<GroupSummary>,
    users: AttachmentList<AttachmentId>,
    accounts: AttachmentList<AttachmentId>,
}

struct AttachmentList<T> {
    items: Vec<T>,
    source: SourceSet,
}

impl Attachments {
    pub(super) fn is_empty(&self) -> bool {
        self.groups.items.is_empty()
            && self.users.items.is_empty()
            && self.accounts.items.is_empty()
    }
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
impl<'a> Guard<'a> {
    pub(super) async fn new<O>(
        client: &'a Client,
        ctx: &'a RequestContext,
        op: &'static str,
        evidence: &'a mut Evidence,
    ) -> Result<Self, Failure<O>> {
        let (caller, sources) = client.classified_caller_source(ctx, op, evidence).await?;
        Ok(Self {
            client,
            ctx,
            op,
            evidence,
            caller,
            actions: Vec::new(),
            policies: BTreeMap::new(),
            sources,
        })
    }

    pub(super) async fn load_actions<O>(&mut self) -> Result<(), Failure<O>> {
        let (actions, source) = self
            .client
            .write_action_source(self.ctx, false, &self.sources, self.evidence)
            .await?;
        self.actions = actions;
        self.sources.extend(&source);
        Ok(())
    }

    pub(super) fn into_sources(self) -> SourceSet {
        self.sources
    }

    pub(super) fn use_attachments(&mut self, attachments: &Attachments) {
        self.sources.extend(&attachments.groups.source);
        self.sources.extend(&attachments.users.source);
        self.sources.extend(&attachments.accounts.source);
    }

    pub(super) async fn policy<O>(&mut self, id: &str) -> Result<Policy, Failure<O>> {
        Ok(self.checked_policy(id).await?.0)
    }

    pub(super) async fn replacement_policy<O>(
        &mut self,
        id: &str,
    ) -> Result<(Policy, Value, SourceSet), Failure<O>> {
        let (snapshot, sources): (PolicyReplacement, _) = self
            .client
            .fetch_policy(self.ctx, id, &self.sources, self.evidence)
            .await
            .map_err(guard_failed)?;
        check_policy_identity(&snapshot.policy, id, self.evidence).map_err(guard_failed)?;
        self.check_response(GET_POLICY, &snapshot.policy)?;
        let statements = snapshot.statements.ok_or_else(|| {
            guard_refusal(
                "iam.GetPolicy: incomplete policy replacement snapshot",
                None,
            )
        })?;
        self.sources.extend(&sources);
        Ok((snapshot.policy, statements, sources))
    }

    async fn checked_policy<O>(&mut self, id: &str) -> Result<(Policy, SourceSet), Failure<O>> {
        let (policy, source) = self
            .client
            .fetch_policy(self.ctx, id, &self.sources, self.evidence)
            .await
            .map_err(guard_failed)?;
        check_policy_identity(&policy, id, self.evidence).map_err(guard_failed)?;
        self.check_response(GET_POLICY, &policy)?;
        self.sources.extend(&source);
        Ok((policy, source))
    }

    pub(super) async fn attachments<O>(&mut self, id: &str) -> Result<Attachments, Failure<O>> {
        let ids = &[("PolicyID", id)];
        let attachments = Attachments {
            groups: self
                .attachment_array("policies-api/v1/policies/{}/groups", ids)
                .await?,
            users: self
                .attachment_array("policies-api/v1/policies/{}/iam-users", ids)
                .await?,
            accounts: self
                .attachment_array("policies-api/v1/policies/{}/service-accounts", ids)
                .await?,
        };
        self.check_ids(
            attachments
                .groups
                .items
                .iter()
                .map(|group| group.id.as_str()),
        )?;
        self.check_ids(
            attachments
                .users
                .items
                .iter()
                .chain(&attachments.accounts.items)
                .map(|id| id.id.as_str()),
        )?;
        Ok(attachments)
    }

    async fn attachment_array<T: Wire + Serialize, O>(
        &mut self,
        route: &'static str,
        ids: &[(&str, &str)],
    ) -> Result<AttachmentList<T>, Failure<O>> {
        let (list, source): (Option<Vec<T>>, _) = self.read(route, LIST_CAP, ids, &[]).await?;
        let list = list.ok_or_else(|| self.refusal("attachment list was null or missing"))?;
        self.check_response(self.op, &list)?;
        Ok(AttachmentList {
            items: list,
            source,
        })
    }

    async fn read<T: Wire + Serialize, O>(
        &mut self,
        route: &'static str,
        cap: usize,
        ids: &[(&str, &str)],
        query: &[(&str, &str)],
    ) -> Result<(T, SourceSet), Failure<O>> {
        let output = self
            .client
            .fetch_source(
                self.ctx,
                Api::Policies,
                &read_operation(self.op, route, cap, false),
                (ids, query),
                &self.sources,
                self.evidence,
            )
            .await
            .map_err(guard_failed)?;
        take_source(output, self.evidence)
    }

    pub(super) async fn attached_protection<O>(
        &mut self,
        attachments: Attachments,
    ) -> Result<Protection, Failure<O>> {
        let mut protection = Protection::None;
        self.sources.extend(&attachments.groups.source);
        for group in attachments.groups.items {
            protection = protection.max(self.group(&group.id).await?);
            if protection == Protection::Caller {
                return Ok(protection);
            }
        }
        self.sources.extend(&attachments.users.source);
        for id in attachments.users.items {
            protection = protection.max(self.user(&id.id).await?);
            if protection == Protection::Caller {
                return Ok(protection);
            }
        }
        self.sources.extend(&attachments.accounts.source);
        if self.is_service_account() && !attachments.accounts.items.is_empty() {
            return Ok(Protection::Caller);
        }
        for id in attachments.accounts.items {
            let attached = self
                .policy_summaries(
                    "policies-api/v1/user-attachments/service-accounts/{}/policies",
                    "ServiceAccountID",
                    &id.id,
                )
                .await?;
            if self
                .any_privileged(attached.iter().map(|policy| policy.id.as_str()))
                .await?
            {
                protection = Protection::Privileged;
            }
        }
        Ok(protection)
    }

    pub(super) fn reject_service_account_caller<O>(&self) -> Result<(), Failure<O>> {
        if self.is_service_account() {
            return self.decide(|_| {
                Err(guard_refusal(
                    &format!(
                        "iam: refused: target is the caller: {}: the caller is a service account",
                        self.op
                    ),
                    Some(WriteError::SelfChange),
                ))
            })?;
        }
        Ok(())
    }

    pub(super) async fn account<O>(&mut self, id: &str) -> Result<Protection, Failure<O>> {
        let attached = self
            .policy_summaries(
                "policies-api/v1/user-attachments/service-accounts/{}/policies",
                "ServiceAccountID",
                id,
            )
            .await?;
        if self
            .any_privileged(attached.iter().map(|policy| policy.id.as_str()))
            .await?
        {
            Ok(Protection::Privileged)
        } else {
            Ok(Protection::None)
        }
    }

    pub(super) fn decide<O, T>(
        &self,
        evaluate: impl FnOnce(crate::wire::product::guard::Decision<'_>) -> T,
    ) -> Result<T, Failure<O>> {
        decide_with_sources(self.evidence, &self.sources, evaluate)
            .map_err(|error| super::writes::not_sent(*error))
    }

    pub(super) fn check_protection<O>(
        &self,
        op: &str,
        protection: Protection,
        reason: &str,
    ) -> Result<(), Failure<O>> {
        self.decide(|decision| protection_error(decision, op, protection, reason))?
    }

    pub(super) async fn membership_protection<O>(
        &mut self,
        user: &str,
        group: &str,
    ) -> Result<Protection, Failure<O>> {
        let common = self.sources.clone();
        let user = self.user(user).await?;
        let user_sources = std::mem::replace(&mut self.sources, common);
        let group = self.group(group).await?;
        self.sources.extend(&user_sources);
        Ok(user.max(group))
    }

    pub(super) async fn group<O>(&mut self, id: &str) -> Result<Protection, Failure<O>> {
        let (group, source): (GroupAttachments, _) = self
            .read(
                "policies-api/v1/groups/{}",
                OBJECT_CAP,
                &[("GroupID", id)],
                &[],
            )
            .await?;
        let (policies, members) = group.checked(self.op, id, self.evidence)?;
        self.sources.extend(&source);
        let mut protection = if self
            .any_privileged(policies.iter().map(String::as_str))
            .await?
        {
            Protection::Privileged
        } else {
            Protection::None
        };
        for id in members {
            protection = protection.max(self.user(&id).await?);
            if protection == Protection::Caller {
                break;
            }
        }
        Ok(protection)
    }

    pub(super) async fn user<O>(&mut self, id: &str) -> Result<Protection, Failure<O>> {
        if self.caller.user_type == "iam-user"
            && !PathIds::WithUnderscore.allows(&self.caller.user_id)
        {
            return Err(guard_refusal(
                "iam: iam.GetCallerIdentity: unsafe caller identity",
                None,
            ));
        }
        self.check_response(self.op, &self.caller)?;
        self.check_ids([self.caller.user_id.as_str(), id])?;
        if !PathIds::Strict.allows(id) {
            return Err(self.refusal("unsafe guard identity"));
        }
        if !self.is_service_account() && crate::go_text::go_equal_fold(id, &self.caller.user_id) {
            return Ok(Protection::Caller);
        }
        let attached = self
            .policy_summaries(
                "policies-api/v1/user-attachments/iam-users/{}/policies",
                "UserID",
                id,
            )
            .await?;
        if self
            .any_privileged(attached.iter().map(|policy| policy.id.as_str()))
            .await?
        {
            return Ok(Protection::Privileged);
        }
        let groups: AttachmentList<UserGroup> = self
            .attachment_array(
                "policies-api/v1/user-attachments/iam-users/{}/groups",
                &[("UserID", id)],
            )
            .await?;
        if groups.items.iter().any(|group| group.policies.is_none()) {
            return Err(self.refusal("a user's group had no policies field"));
        }
        self.sources.extend(&groups.source);
        for group in groups.items {
            self.check_ids([group.id.as_str()])?;
            if self
                .any_privileged(group.policies.iter().flatten().map(String::as_str))
                .await?
            {
                return Ok(Protection::Privileged);
            }
        }
        Ok(Protection::None)
    }

    async fn policy_summaries<O>(
        &mut self,
        route: &'static str,
        field: &str,
        id: &str,
    ) -> Result<Vec<PolicySummary>, Failure<O>> {
        let (page, source): (AttachmentPage, _) = self
            .read(
                route,
                LIST_CAP,
                &[(field, id)],
                &[("pageNumber", "0"), ("pageSize", "10000")],
            )
            .await?;
        self.check_response(self.op, &page)?;
        let data = page
            .data
            .ok_or_else(|| self.refusal("attachment list response had no data field"))?;
        let total = page
            .total_items
            .ok_or_else(|| self.refusal("attachment list response had no totalItems field"))?;
        if usize::try_from(total).ok() != Some(data.len()) {
            return Err(self.refusal("attachment list item count does not match totalItems"));
        }
        if page.total_pages.is_some_and(|pages| pages > 1) {
            return Err(self.refusal("attachment list reports more than one page"));
        }
        self.sources.extend(&source);
        Ok(data)
    }

    async fn any_privileged<'b, O>(
        &mut self,
        ids: impl IntoIterator<Item = &'b str>,
    ) -> Result<bool, Failure<O>> {
        for id in ids {
            self.check_ids([id])?;
            if !self.policies.contains_key(id) {
                let (policy, source) = self.checked_policy(id).await?;
                self.policies.insert(id.to_owned(), (policy, source));
            }
            if let Some((policy, source)) = self.policies.get(id) {
                self.sources.extend(source);
                if self.privileged(&policy.statements)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(super) fn privileged<O>(&self, statements: &[Statement]) -> Result<bool, Failure<O>> {
        self.check_response(ACTIONS, &self.actions)?;
        self.check_response(GET_POLICY, &statements)?;
        Ok(statements.is_empty()
            || statements.iter().any(|statement| {
                !crate::go_text::go_equal_fold(&statement.effect, "deny")
                    && (!crate::go_text::go_equal_fold(&statement.effect, "allow")
                        || statement.actions.is_empty()
                        || statement
                            .actions
                            .iter()
                            .any(|action| action_is_privileged(action, &self.actions)))
            }))
    }

    fn check_response<O>(&self, op: &str, value: &impl Serialize) -> Result<(), Failure<O>> {
        if serde_json::to_value(value).is_ok_and(|value| !self.evidence.output_reflects(&value)) {
            return Ok(());
        }
        Err(guard_refusal(
            &format!("iam: {op}: unsafe guard response"),
            None,
        ))
    }

    fn check_ids<'b, O>(&self, ids: impl IntoIterator<Item = &'b str>) -> Result<(), Failure<O>> {
        if ids.into_iter().any(|id| self.evidence.id_reflects(id)) {
            return Err(self.refusal("unsafe guard identity"));
        }
        Ok(())
    }

    fn is_service_account(&self) -> bool {
        matches!(self.caller.user_type.as_str(), "user-sa" | "service-sa")
    }

    fn refusal<O>(&self, reason: &str) -> Failure<O> {
        guard_refusal(&format!("iam: guard: {}: {reason}", self.op), None)
    }
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
fn protection_error<O>(
    decision: crate::wire::product::guard::Decision<'_>,
    op: &str,
    protection: Protection,
    reason: &str,
) -> Result<(), Failure<O>> {
    match protection {
        Protection::None => Ok(()),
        Protection::Caller => Err(guard_refusal(
            &format!(
                "iam: refused: target is the caller: {op}: the change would affect the caller's own rights"
            ),
            Some(WriteError::SelfChange),
        )),
        Protection::Privileged => Err(super::writes::decided_refusal(
            decision,
            super::writes::ProofRefusal::Privileged,
            &format!("iam: refused: target is protected: {op}: {reason}"),
        )),
    }
}

fn action_is_privileged(pattern: &str, actions: &[String]) -> bool {
    static VALID: LazyLock<Result<Regex, regex_lite::Error>> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9*]+(-[A-Za-z0-9*]+)*(:[A-Za-z0-9*]+)?$"));
    if !VALID.as_ref().is_ok_and(|valid| valid.is_match(pattern)) {
        return true;
    }
    let pattern = crate::go_text::go_lower(pattern);
    if matches!(pattern.as_str(), "*" | "*:*" | "iam:*") {
        return true;
    }
    let expression = format!("^{}$", pattern.replace('*', ".*"));
    Regex::new(&expression).map_or(true, |pattern| {
        actions.iter().any(|action| pattern.is_match(action))
    })
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
impl Client {
    async fn fetch_policy<T: Wire + Serialize, O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(T, SourceSet), Failure<O>> {
        let response = self
            .fetch_source(
                ctx,
                Api::Policies,
                &read_operation(GET_POLICY, POLICY, OBJECT_CAP, false),
                (&[("PolicyID", id)], &[]),
                sources,
                evidence,
            )
            .await?;
        take_source(response, evidence)
    }

    pub(super) async fn confirm_policy<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<Policy, Failure<O>> {
        let (mut policy, _) = self.fetch_policy(ctx, id, sources, evidence).await?;
        check_policy_identity(&policy, id, evidence)?;
        policy.screen(evidence);
        Ok(policy)
    }
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
fn check_policy_identity<O>(
    policy: &Policy,
    id: &str,
    evidence: &Evidence,
) -> Result<(), Failure<O>> {
    confirmed_identity(
        &policy.id,
        id,
        "iam.GetPolicy: policy identity is unproven",
        evidence,
    )
}

#[cfg(test)]
mod folding_tests {
    use super::*;

    #[tokio::test]
    async fn caller_comparison_requires_valid_attachment_id() {
        use crate::wire::test_server::{Response, Server};
        let server = Server::start(vec![Response::Http {
            status: "404 Not Found".into(),
            headers: vec![("Content-Length".into(), "0".into())],
            body: Vec::new(),
        }]);
        let config = crate::Config::new(
            crate::ConfigOptions::default()
                .with_region("han-1".into())
                .with_project_id("unscoped".into())
                .with_static_token(crate::Secret::new("toy-bearer"))
                .with_endpoint_overrides(crate::EndpointOverrides {
                    dashboard: Some(format!("{}/dashboard/", server.origin)),
                    iam: Some(format!("{}/iam/", server.origin)),
                    ..Default::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let client = Client::new(&config);
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let mut caller = GetCallerIdentityOutput::default();
        caller.user_id = "K".into();
        caller.user_type = "iam-user".into();
        let mut guard = Guard {
            client: &client,
            ctx: &ctx,
            op: "test",
            evidence: &mut evidence,
            caller,
            actions: Vec::new(),
            policies: BTreeMap::new(),
            sources: SourceSet::default(),
        };
        assert!(matches!(
            guard.user::<()>("k").await,
            Ok(Protection::Caller)
        ));
        assert!(guard.user::<()>("K").await.is_err());
        assert_eq!(server.requests(), 0);
        assert!(!matches!(
            guard.user::<()>("other").await,
            Ok(Protection::Caller)
        ));
    }

    #[test]
    fn action_patterns_refuse_unrecognized_unicode() {
        let names = vec!["iam:create".into()];
        assert!(action_is_privileged("İAM:*", &names));
        assert!(action_is_privileged("iam:create", &names));
        assert!(!action_is_privileged("iam:read", &names));
    }
}
