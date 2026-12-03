use std::collections::{BTreeMap, HashMap};

use serde::Serialize;
use serde_json::value::RawValue;

use super::principal_guard::{guard_read, optional_field, require_safe};
use super::wire::{ObservedResponse, Wire};
use super::writes::{
    confirmed_identity, error_reason, guard_failed, guard_refusal, not_sent, take_source,
};
use super::{Api, Client, LIST_CAP, OBJECT_CAP, Operation, UserDetail, WriteError, read_operation};
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet, decide_with_sources},
    operation::RefusedGuard,
    options::PathIds,
};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, ErrorClass, Failure, RecoveryAdvice, RequestContext};

pub(super) const USER: &str = "accounts-api/v1/iam-users/{}";
const USER_POLICIES: &str = "policies-api/v1/user-attachments/iam-users/{}/policies";
const USER_GROUPS: &str = "policies-api/v1/user-attachments/iam-users/{}/groups";

#[derive(Default)]
pub(super) enum CreateAck {
    #[default]
    Empty,
    WithoutId(Box<crate::wire::product::guard::AcknowledgedId>),
    Object(Box<crate::wire::product::guard::AcknowledgedId>),
}

impl CreateAck {
    pub(super) fn empty_receipt(&self) -> Option<&crate::wire::product::guard::AcknowledgedId> {
        match self {
            Self::WithoutId(receipt) => Some(receipt),
            Self::Empty | Self::Object(_) => None,
        }
    }
}

impl Wire for CreateAck {
    const SHAPE: Shape<'static> = Shape::Object(&[ShapeField {
        name: "id",
        shape: Shape::Any,
    }]);

    fn decode(_: &RawValue) -> Result<Self, serde_json::Error> {
        Ok(Self::Empty)
    }

    fn decode_acknowledgement(
        raw: &RawValue,
        receipt: crate::wire::product::guard::CleanReceipt<'_>,
    ) -> Result<Self, crate::iam::wire::AcknowledgementError> {
        let fields: BTreeMap<String, &RawValue> = serde_json::from_str(raw.get())?;
        let id = super::wire::field(&fields, "id")
            .map(|raw| serde_json::from_str::<String>(raw.get()))
            .transpose()?
            .unwrap_or_default();
        Ok(if id.is_empty() {
            Self::WithoutId(Box::new(receipt.bind_id("")?))
        } else {
            Self::Object(Box::new(receipt.bind_id(&id)?))
        })
    }
}

#[derive(Default, Serialize)]
struct UserGroup {
    id: String,
    policies: Option<Vec<String>>,
}

impl Wire for UserGroup {
    const SHAPE: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "id",
            shape: Shape::Any,
        },
        ShapeField {
            name: "policies",
            shape: Vec::<String>::SHAPE,
        },
    ]);

    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        let fields: BTreeMap<String, &RawValue> =
            serde_json::from_str::<Option<_>>(raw.get())?.unwrap_or_default();
        Ok(Self {
            id: optional_field(&fields, "id")?.unwrap_or_default(),
            policies: optional_field(&fields, "policies")?,
        })
    }

    fn scan_operands(&self, scan: &crate::wire::product::output::FieldScan<'_>, _: bool) -> bool {
        self.id.scan_operands(scan, true) || self.policies.scan_operands(scan, true)
    }
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
impl Client {
    pub(super) async fn fetch_verified_user<O>(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(UserDetail, SourceSet), Failure<O>> {
        let operation = Operation {
            sensitive: true,
            reflection: crate::wire::product::operation::Reflection::Refuse,
            ..read_operation(op, USER, OBJECT_CAP, false)
        };
        let user: Guarded<Option<UserDetail>> = self
            .fetch_source(
                ctx,
                Api::Accounts,
                &operation,
                (&[("UserID", id)], &[]),
                sources,
                evidence,
            )
            .await?;
        let (user, user_source) = take_source(user, evidence)?;
        let invalid = || {
            guard_refusal(
                &format!("iam: {op}: target identity or origin is unproven"),
                None,
            )
        };
        let user = user.ok_or_else(invalid)?;
        confirmed_identity::<O>(&user.id, id, "user identity is unproven", evidence)
            .map_err(|_| invalid())?;
        if user.from != "iam" || evidence.id_reflects(&user.id) || evidence.id_reflects(&user.from)
        {
            return Err(invalid());
        }
        require_safe(&user, "IAM user response withheld", evidence)?;
        Ok((user, user_source))
    }

    pub(super) async fn guard_user<O>(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        id: &str,
        administer: bool,
        evidence: &mut Evidence,
    ) -> Result<(UserDetail, SourceSet), Failure<O>> {
        let (caller, mut sources) = self.classified_caller_source(ctx, op, evidence).await?;
        if caller.user_type == "iam-user" {
            if !PathIds::Strict.allows(&caller.user_id) || evidence.id_reflects(&caller.user_id) {
                return Err(decide_with_sources(evidence, &sources, |decision| {
                    super::writes::decided_refusal(
                        decision,
                        super::writes::ProofRefusal::Privileged,
                        &format!(
                            "iam: refused: target is protected: {op}: caller identity is unusable"
                        ),
                    )
                })
                .unwrap_or_else(|error| not_sent(*error)));
            }
            if crate::go_text::go_equal_fold(&caller.user_id, id) {
                return Err(decide_with_sources(evidence, &sources, |_| {
                    guard_refusal(
                        &format!("iam: refused: target is the caller: {op}"),
                        Some(WriteError::SelfChange),
                    )
                })
                .unwrap_or_else(|error| not_sent(*error)));
            }
        }
        let (target, target_source) = self
            .fetch_verified_user(ctx, op, id, &sources, evidence)
            .await
            .map_err(|failure: Failure<O>| {
                if failure.error().detail::<ObservedResponse>().is_some()
                    || failure
                        .error()
                        .api_error()
                        .and_then(crate::ApiError::observed_status)
                        .is_some()
                    || pre_send_source_refusal(op, failure.error())
                {
                    guard_failed(failure)
                } else {
                    unproven_origin(op, Some(failure.into_parts().0), evidence)
                }
            })?;
        sources.extend(&target_source);
        if !administer {
            return Ok((target, sources));
        }
        let (actions, action_source) = self
            .write_action_source(ctx, true, &sources, evidence)
            .await?;
        sources.extend(&action_source);
        let (direct, direct_source) = self
            .paged_policy_ids(ctx, op, USER_POLICIES, ("UserID", id), &sources, evidence)
            .await?;
        sources.extend(&direct_source);
        let mut seen = HashMap::new();
        let protected = |evidence: &Evidence, sources: &SourceSet| {
            decide_with_sources(evidence, sources, |decision| {
                super::writes::decided_refusal(
                    decision,
                    super::writes::ProofRefusal::Privileged,
                    &format!("{op}: iam: refused: target is protected"),
                )
            })
            .unwrap_or_else(|error| not_sent(*error))
        };
        if self
            .policy_ids_are_privileged(ctx, direct, &actions, &mut seen, &mut sources, evidence)
            .await?
        {
            return Err(protected(evidence, &sources));
        }
        let groups: Guarded<Option<Vec<UserGroup>>> = self
            .fetch_source(
                ctx,
                Api::Policies,
                &guard_read(op, USER_GROUPS, LIST_CAP),
                (&[("UserID", id)], &[]),
                &sources,
                evidence,
            )
            .await
            .map_err(guard_failed)?;
        let (groups, groups_source) = take_source(groups, evidence)?;
        sources.extend(&groups_source);
        let groups = groups.ok_or_else(|| {
            guard_refusal(
                &format!("iam: guard: {op}: attachment list was null or missing"),
                None,
            )
        })?;
        for group in groups {
            if evidence.id_reflects(&group.id) {
                return Err(guard_refusal("IAM user group identity withheld", None));
            }
            let policies = group.policies.ok_or_else(|| {
                guard_refusal(
                    &format!("iam: guard: {op}: a user's group had no policies field"),
                    None,
                )
            })?;
            if self
                .policy_ids_are_privileged(
                    ctx,
                    policies,
                    &actions,
                    &mut seen,
                    &mut sources,
                    evidence,
                )
                .await?
            {
                return Err(protected(evidence, &sources));
            }
        }
        if evidence.id_reflects(id) || evidence.id_reflects(&target.id) {
            return Err(unproven_origin(op, None, evidence));
        }
        require_safe(&target, "IAM user response withheld", evidence)?;
        Ok((target, sources))
    }
}

fn pre_send_source_refusal(op: &str, error: &Error) -> bool {
    if error
        .detail::<RecoveryAdvice>()
        .is_some_and(|advice| advice.message().contains("unsafe cached guard response"))
    {
        return true;
    }
    error.detail::<RefusedGuard>().is_some()
        && !error.is_body_too_large()
        && error.detail::<super::DecodeError>().is_none()
        && !error
            .api_error()
            .is_some_and(|api| api.is_for_operation(op))
}

pub(super) fn valid_username(username: &str) -> bool {
    !username.is_empty()
        && username.len() <= 4096
        && !username
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

fn unproven_origin<O>(op: &str, cause: Option<Error>, evidence: &Evidence) -> Failure<O> {
    const REFUSAL: &str = "iam: refused: target IAM origin is unproven";
    let message = format!("{REFUSAL}: {op}: target identity or origin is unproven");
    let (error, message) = match cause {
        Some(cause) => {
            let message = format!(
                "{op}: read target user: {REFUSAL}: {}",
                error_reason(&cause)
            );
            (Error::new(ErrorClass::Api).with_cause(cause), message)
        }
        None => (Error::new(ErrorClass::Api), message),
    };
    let message = if evidence.can_retain_partial() && !evidence.text_reflects(&message) {
        &message
    } else {
        REFUSAL
    };
    not_sent(
        error
            .with_outer_detail(WriteError::OriginNotIam)
            .with_outer_detail(RecoveryAdvice::new(message)),
    )
}
