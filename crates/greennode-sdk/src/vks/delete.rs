use super::{
    Client,
    write::{not_sent, valid_id, wait_cluster},
};
use crate::RequestContext;
use crate::wire::product::{
    evidence::Evidence,
    guard::decide_with_sources,
    operation::{self, Operation, Output},
    options::Options,
    redirect::{Classification, Retry},
    retry,
};
use crate::wire::strict_json::Shape;
use crate::{Error, ErrorClass, Failure, WriteDispatch};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};

/// Selects an exact cluster for deletion.
#[derive(Clone)]
pub struct DeleteClusterInput {
    /// Cluster ID containing only ASCII letters, digits, and hyphens.
    pub cluster_id: String,
    /// Return after acceptance without waiting for confirmed absence.
    pub no_wait: bool,
}

crate::error::debug_record!(DeleteClusterInput {
    cluster_id,
    no_wait
});

impl DeleteClusterInput {
    /// Selects the cluster and waits for confirmed absence by default.
    pub fn new(cluster_id: impl Into<String>) -> Self {
        Self {
            cluster_id: cluster_id.into(),
            no_wait: false,
        }
    }
}

/// Reports whether absence was confirmed after deletion.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeleteClusterOutput {
    /// True only when a subsequent read confirms absence.
    #[serde(rename = "Deleted")]
    pub deleted: bool,
}

crate::wire::product::output::public_fields!(DeleteClusterOutput { deleted });

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct Acknowledgement {}

impl Output for Acknowledgement {
    const SCHEMA: Shape<'static> = Shape::Object(&[]);

    fn decode_response(
        operation: &Operation,
        response: &crate::wire::product::sender::Response,
    ) -> Result<Self, Box<Error>> {
        if operation.success.contains(&response.status) {
            response.check_discarded_acknowledgement(operation.id)?;
        }
        operation::decode_response(operation, response)
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Deletes one exact cluster and, unless requested otherwise, waits up to 30 minutes for absence.
    /// An unconfirmed result retains partial output and write dispatch evidence.
    pub async fn delete_cluster(
        &self,
        ctx: &RequestContext,
        input: DeleteClusterInput,
    ) -> Result<DeleteClusterOutput, Failure<DeleteClusterOutput>> {
        crate::wire::product::exit::finish!("vks.DeleteCluster", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; cluster_id, no_wait);
            self.write_base()?;
            if !self.session.locked_delete_endpoints_allowed() {
                return Err(not_sent(Error::new(ErrorClass::InvalidConfig)));
            }
            self.delete_cluster_inner(ctx, input).await
        })
    }

    pub(super) async fn delete_cluster_inner(
        &self,
        ctx: &RequestContext,
        input: DeleteClusterInput,
    ) -> Result<DeleteClusterOutput, Failure<DeleteClusterOutput>> {
        if !valid_id(&input.cluster_id) {
            return Err(not_sent(Error::new(ErrorClass::InvalidInput).with_detail("greennode: invalid input: vks.DeleteCluster: ClusterID must be non-empty and contain only letters, digits, and hyphens")));
        }
        let mut evidence = Evidence::for_write();
        let base = self
            .base()
            .map_err(|failure: Failure<DeleteClusterOutput>| {
                let (error, _, _) = failure.into_parts();
                not_sent(error)
            })?;
        let invalid = || not_sent(operation::unsafe_guard_response("vks.DeleteCluster"));
        let target_url = url::Url::parse(
            &base
                .route("v1/clusters", &[&input.cluster_id])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let caller_base = self
            .session
            .endpoints()
            .dashboard
            .as_ref()
            .ok_or_else(invalid)?;
        let caller_url = url::Url::parse(
            &caller_base
                .route("accounts-api/v1/auth/userinfo", &[])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let request = |operation, method, route, url| {
            crate::wire::product::target_lock::TargetRequest::new(
                operation,
                method,
                route,
                url,
                bytes::Bytes::new(),
            )
        };
        let lock = crate::wire::product::target_lock::TargetLock::new(
            request(
                "vks.GetCluster",
                Method::GET,
                "v1/clusters/{}",
                target_url.clone(),
            ),
            vec![request(
                "iam.GetCallerIdentity",
                Method::GET,
                "accounts-api/v1/auth/userinfo",
                caller_url,
            )],
            request(
                "vks.DeleteCluster",
                Method::DELETE,
                "v1/clusters/{}",
                target_url.clone(),
            ),
            vec![request(
                "vks.GetCluster",
                Method::GET,
                "v1/clusters/{}",
                target_url,
            )],
            (self.session.region(), "vks", None, false),
        )
        .map_err(|error| not_sent(*error))?;
        let target = crate::wire::product::absence::AbsenceRoute::global(
            "vks.GetCluster",
            "GET",
            "v1/clusters/{}",
        );
        let preflight = loop {
            let pass = async {
                let sources = crate::wire::product::target_lock::verify_route(
                    &self.session,
                    ctx,
                    &lock,
                    &mut evidence,
                    ("vks.GetCluster", Method::GET, "v1/clusters/{}"),
                )
                .await?;
                self.cluster_state_locked(
                    ctx,
                    &input.cluster_id,
                    &sources,
                    &mut evidence,
                    Some(&lock),
                )
                .await
            }
            .await;
            match pass {
                Ok(result) => break result,
                Err(_) if lock.restart_after_unauthorized() => continue,
                Err(error) => {
                    if crate::wire::product::absence::is_not_found_diagnostic(&error) {
                        match error.empty_absence_sources(target, &[&input.cluster_id]) {
                            Ok(Some(sources))
                                if decide_with_sources(&evidence, &sources, |_| ()).is_ok() =>
                            {
                                return Err(not_sent(
                                    crate::wire::product::absence::proven_not_found(
                                        "vks.DeleteCluster",
                                        &evidence,
                                    ),
                                ));
                            }
                            Err(refusal) => {
                                return Err(not_sent(refusal.map_preflight(*error, |cause| {
                                    operation::unsafe_guard_response("vks.GetCluster")
                                        .with_cause(cause)
                                })));
                            }
                            _ => {}
                        }
                        return Err(not_sent(operation::unsafe_guard_response("vks.GetCluster")));
                    }
                    return Err(not_sent(*error));
                }
            }
        };
        let preflight_sources = preflight
            .sources()
            .map_err(|error| not_sent(*error))?
            .clone();
        let origin_project = self
            .session
            .project_id_context(ctx)
            .await
            .map_err(|error| not_sent(*error))?;
        lock.activate(&evidence, &preflight_sources, origin_project.as_deref())
            .map_err(|error| not_sent(*error))?;
        let preflight_sources = crate::wire::product::target_lock::verify_route(
            &self.session,
            ctx,
            &lock,
            &mut evidence,
            ("vks.DeleteCluster", Method::DELETE, "v1/clusters/{}"),
        )
        .await
        .map_err(|error| not_sent(*error))?;
        let _ = preflight
            .into_checked(&evidence)
            .map_err(|error| not_sent(*error))?;
        let output = DeleteClusterOutput::default();
        let operation = delete_operation();
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        let delete_options = Options {
            target_lock: Some(&lock),
            ..Options::with_sources(&preflight_sources)
        };
        if let Err(failure) = operation::execute_with_evidence::<Acknowledgement>(
            runtime,
            base,
            &operation,
            &delete_options,
            &[&input.cluster_id],
            &[],
            self.session.bearer_source(),
            bytes::Bytes::new(),
            &mut evidence,
        )
        .await
        {
            let (error, _, dispatch) = failure.into_parts();
            if dispatch == WriteDispatch::NotSent {
                return Err(not_sent(error));
            }
            if error.class() == ErrorClass::Auth
                && error.api_error().and_then(crate::ApiError::observed_status) == Some(401)
            {
                return Err(Failure::new(
                    super::safe_error("vks.DeleteCluster", error),
                    None,
                    dispatch,
                ));
            }
            return Err(unsettled(
                super::safe_error("vks.DeleteCluster", error),
                output,
                dispatch,
            ));
        }
        if input.no_wait {
            return Ok(output);
        }
        let mut carried = preflight_sources.clone();
        wait_cluster(
            ctx,
            self.session.clock(),
            &mut evidence,
            async |wait, evidence| {
                let mut sources = carried.clone();
                match self
                    .cluster_state_locked(wait, &input.cluster_id, &sources, evidence, Some(&lock))
                    .await
                {
                    Err(error) => {
                        let absence =
                            match error.empty_absence_sources(target, &[&input.cluster_id]) {
                                Ok(Some(absence)) => absence,
                                Ok(None) => return Err(error),
                                Err(refusal) => return Err(refusal.into_error(*error)),
                            };
                        sources.extend(&absence);
                        decide_with_sources(evidence, &sources, |_| true)
                    }
                    Ok(status) => {
                        let current = status.sources()?.clone();
                        sources.extend(&current);
                        let _ = status.into_checked(evidence)?;
                        decide_with_sources(evidence, &sources, |_| ())?;
                        carried = preflight_sources.clone();
                        carried.extend(&current);
                        Ok(false)
                    }
                }
            },
        )
        .await
        .map_err(|error| unsettled(*error, output, WriteDispatch::MayHaveBeenSent))?;
        Ok(DeleteClusterOutput { deleted: true })
    }
}

fn unsettled(
    error: Error,
    output: DeleteClusterOutput,
    dispatch: WriteDispatch,
) -> Failure<DeleteClusterOutput> {
    let mut message = String::from(
        "vks.DeleteCluster: inspect inventory and billing before another mutation: greennode: write outcome not confirmed",
    );
    if let Some(api) = error.api_error() {
        use std::fmt::Write as _;
        let _ = write!(message, "\n{}", api.go_text());
    } else {
        let cause = match error.class() {
            ErrorClass::Cancelled => "operation cancelled",
            ErrorClass::DeadlineExceeded => "deadline exceeded",
            _ => "request failed",
        };
        message.push('\n');
        message.push_str(cause);
    }
    Failure::new(
        Error::new(ErrorClass::NotSettled)
            .with_detail(message)
            .with_cause(error),
        Some(output),
        dispatch,
    )
}

fn delete_operation() -> Operation {
    Operation {
        id: "vks.DeleteCluster",
        template: "v1/clusters/{}",
        method: Method::DELETE,
        class: Classification::Write,
        retry: Retry::Once,
        success: &[StatusCode::OK, StatusCode::ACCEPTED],
        cap: 8 << 20,
        allow_recovery: false,
        allow_empty: true,
        no_output: false,
        keep_status: false,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: true,
        reflection: crate::wire::product::operation::Reflection::Redact,
        no_redirect: true,
        report_redirect: true,
        retry_config: retry::Config::default(),
    }
}
