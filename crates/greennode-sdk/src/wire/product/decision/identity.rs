use crate::discovery::{ProjectMetadata, ProjectRead};
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet},
    operation,
    options::Options,
    output::{FieldScan, PublicOutput},
    redirect::{Classification, Retry},
    retry,
    sender::{BearerSource, Response},
};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, RequestContext, config::Session};
use hmac::{Hmac, KeyInit, Mac};
use http::Method;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CallerIdentity {
    pub(in crate::wire::product) user_id: String,
    pub(in crate::wire::product) account_id: i64,
    pub(in crate::wire::product) user_type: String,
}

crate::error::debug_record!(CallerIdentity unit);

impl PublicOutput for CallerIdentity {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        scan.field(&self.user_id, identifier, "userId", "user_id")
            || scan.field(&self.account_id, identifier, "accountId", "account_id")
            || scan.field(&self.user_type, identifier, "userType", "user_type")
    }
}

impl operation::Output for CallerIdentity {
    const SCHEMA: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "userId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "accountId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "userType",
            shape: Shape::Any,
        },
    ]);
}

impl CallerIdentity {
    pub(in crate::wire::product) fn mac(&self, key: &[u8]) -> Option<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
        mac.update(b"greennode caller\0");
        let user_len = u64::try_from(self.user_id.len()).ok()?;
        let type_len = u64::try_from(self.user_type.len()).ok()?;
        mac.update(&user_len.to_be_bytes());
        mac.update(self.user_id.as_bytes());
        mac.update(&self.account_id.to_be_bytes());
        mac.update(&type_len.to_be_bytes());
        mac.update(self.user_type.as_bytes());
        Some(mac)
    }
}

pub(crate) trait Gate: Sync {
    fn project_discovery(&self) -> Option<&crate::discovery::Discovery> {
        None
    }

    fn operation(&self) -> &'static str;
    fn options<'a>(&'a self, options: Options<'a>) -> Options<'a>;
    fn accept_caller(&self, caller: &CallerIdentity) -> Result<(), Box<Error>>;
    fn refuse(&self);
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
struct CallerReply {
    #[serde(skip)]
    guarded: Option<Guarded<CallerIdentity>>,
}

impl operation::Output for CallerReply {
    const SCHEMA: Shape<'static> = <CallerIdentity as operation::Output>::SCHEMA;

    fn decode_response(op: &operation::Operation, response: &Response) -> Result<Self, Box<Error>> {
        response
            .classify(op.id, op.success, (true, op.sensitive, op.retry), false)
            .map_err(|error| mark_probe(Some(response), error))?;
        let evidence = Evidence::from_credentials(&response.credentials);
        let guarded = response.decode_source(&evidence, |_| {
            operation::decode_response::<CallerIdentity>(op, response)
        })?;
        Ok(Self {
            guarded: Some(guarded),
        })
    }
}

#[derive(Debug)]
pub(crate) struct ProbeStatus {
    pub(crate) status: u16,
    pub(crate) sources: Option<SourceSet>,
}

impl crate::error::DetailValue for ProbeStatus {}

pub(crate) fn mark_probe(response: Option<&Response>, error: Box<Error>) -> Box<Error> {
    let Some((response, status)) = response.and_then(|response| {
        response
            .clean_error_status()
            .filter(|status| *status != 401)
            .map(|status| (response, status))
    }) else {
        return error;
    };
    let sources = if response.failure_declared() {
        match error.declared_status_sources(status) {
            Ok(Some(sources)) => Some(sources),
            _ => return error,
        }
    } else {
        None
    };
    Box::new(error.with_private_detail(ProbeStatus { status, sources }))
}

pub(super) fn with_attempt_sources(error: Box<Error>, accumulated: &SourceSet) -> Box<Error> {
    let Some((status, failed)) = error
        .internal_detail::<ProbeStatus>()
        .and_then(|probe| Some((probe.status, probe.sources.as_ref()?)))
    else {
        return error;
    };
    let mut sources = accumulated.clone();
    sources.extend(failed);
    Box::new(error.with_private_detail(ProbeStatus {
        status,
        sources: Some(sources),
    }))
}

fn invalid_probe(operation: &'static str, error: Box<Error>) -> Box<Error> {
    let probe = error
        .internal_detail::<ProbeStatus>()
        .map(|probe| ProbeStatus {
            status: probe.status,
            sources: probe.sources.clone(),
        });
    match error.api_error() {
        Some(api)
            if !error.has_class(crate::ErrorClass::PermissionDenied)
                && !error.has_class(crate::ErrorClass::Auth)
                && api.code() != "InvalidResponse" =>
        {
            let refusal = Box::new(operation::unsafe_guard_response(operation));
            match probe {
                Some(probe) => Box::new(refusal.with_private_detail(probe)),
                None => refusal,
            }
        }
        _ => error,
    }
}

pub(crate) async fn read_caller(
    session: &Session,
    ctx: &RequestContext,
    gate: &dyn Gate,
    evidence: &mut Evidence,
    sources: &SourceSet,
    source: &dyn BearerSource,
) -> Result<(Guarded<CallerIdentity>, CallerIdentity), Box<Error>> {
    let base = session
        .endpoints()
        .dashboard
        .as_ref()
        .ok_or_else(|| Box::new(operation::unsafe_guard_response("iam.GetCallerIdentity")))?;
    let op = operation::Operation {
        id: "iam.GetCallerIdentity",
        template: "accounts-api/v1/auth/userinfo",
        method: Method::GET,
        class: Classification::Read,
        retry: Retry::Once,
        success: &[http::StatusCode::OK],
        cap: 256 << 10,
        allow_recovery: false,
        allow_empty: false,
        no_output: false,
        keep_status: false,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: true,
        reflection: operation::Reflection::Guard,
        no_redirect: true,
        report_redirect: true,
        retry_config: retry::Config::default(),
    };
    let options = gate.options(Options::with_sources(sources));
    let mut jitter = || session.retry_jitter();
    let runtime = session.runtime_with_gate(ctx, &mut jitter, Some(gate))?;
    let (_, reply) = operation::execute_with_evidence::<CallerReply>(
        runtime,
        base,
        &op,
        &options,
        &[],
        &[],
        source,
        bytes::Bytes::new(),
        evidence,
    )
    .await
    .map_err(|failure| invalid_probe(op.id, Box::new(failure.into_parts().0)))?;
    let caller = reply
        .guarded
        .ok_or_else(|| Box::new(operation::unsafe_guard_response(op.id)))?;
    let mut seen = None;
    let caller = caller.try_map(evidence, |caller| {
        if caller.user_id.trim().is_empty()
            || caller.account_id <= 0
            || !matches!(
                caller.user_type.as_str(),
                "iam-user" | "root-user" | "user-sa"
            )
        {
            gate.refuse();
            return Err(Box::new(operation::unsafe_guard_response(op.id)));
        }
        gate.accept_caller(&caller)?;
        seen = Some(caller.clone());
        Ok(caller)
    })?;
    let seen = seen.ok_or_else(|| Box::new(operation::unsafe_guard_response(op.id)))?;
    Ok((caller, seen))
}

pub(crate) async fn read_project(
    session: &Session,
    ctx: &RequestContext,
    gate: &dyn Gate,
    evidence: &mut Evidence,
    sources: &SourceSet,
    (source, read): (&dyn BearerSource, ProjectRead),
) -> Result<ProjectMetadata, Box<Error>> {
    let mut jitter = || session.retry_jitter();
    let runtime = session.runtime_with_gate(ctx, &mut jitter, Some(gate))?;
    let discovery = runtime
        .discovery
        .ok_or_else(|| Box::new(operation::unsafe_guard_response(gate.operation())))?;
    let base = session
        .endpoints()
        .vserver
        .as_ref()
        .ok_or_else(|| Box::new(Error::new(crate::ErrorClass::InvalidConfig)))?;
    discovery
        .require_with_lock(
            runtime,
            base,
            source,
            session.region(),
            read,
            evidence,
            None,
            Some((gate, sources)),
        )
        .await
        .map_err(|error| invalid_probe(crate::discovery::LIST_PROJECTS, error))
        .and_then(ProjectMetadata::from_selection)
}
