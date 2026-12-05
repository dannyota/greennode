use super::{
    Client,
    write::{not_sent, valid_id, wait_cluster},
};
use crate::RequestContext;
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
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
    const SCHEMA: Shape<'static> = Shape::Any;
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
        let empty = SourceSet::default();
        let target = crate::wire::product::absence::AbsenceRoute::global(
            "vks.GetCluster",
            "GET",
            "v1/clusters/{}",
        );
        let preflight = self
            .cluster_state(ctx, &input.cluster_id, &empty, &mut evidence)
            .await
            .map_err(|error| {
                if crate::wire::product::absence::is_not_found_diagnostic(&error) {
                    match error.empty_absence_sources(target, &[&input.cluster_id]) {
                        Some(sources)
                            if decide_with_sources(&evidence, &sources, |_| ()).is_ok() =>
                        {
                            return not_sent(crate::wire::product::absence::proven_not_found(
                                "vks.DeleteCluster",
                                &evidence,
                            ));
                        }
                        _ => return not_sent(operation::unsafe_guard_response("vks.GetCluster")),
                    }
                }
                not_sent(*error)
            })?;
        let preflight_sources = preflight
            .sources()
            .map_err(|error| not_sent(*error))?
            .clone();
        let _ = preflight
            .into_checked(&evidence)
            .map_err(|error| not_sent(*error))?;
        let output = DeleteClusterOutput::default();
        let operation = delete_operation();
        let base = self
            .base()
            .map_err(|failure: Failure<DeleteClusterOutput>| {
                let (error, _, _) = failure.into_parts();
                not_sent(error)
            })?;
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        let delete_options = Options::with_sources(&preflight_sources);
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
            return Err(unsettled(
                super::safe_error("vks.DeleteCluster", &error),
                output,
                dispatch,
            ));
        }
        if input.no_wait {
            return Ok(output);
        }
        let mut carried = preflight_sources;
        wait_cluster(
            ctx,
            self.session.clock(),
            &mut evidence,
            async |wait, evidence| {
                let mut sources = carried.clone();
                match self
                    .cluster_state(wait, &input.cluster_id, &sources, evidence)
                    .await
                {
                    Err(error) => {
                        let Some(absence) =
                            error.empty_absence_sources(target, &[&input.cluster_id])
                        else {
                            return Err(error);
                        };
                        sources.extend(&absence);
                        decide_with_sources(evidence, &sources, |_| true)
                    }
                    Ok(status) => {
                        let current = status.sources()?.clone();
                        sources.extend(&current);
                        let _ = status.into_checked(evidence)?;
                        decide_with_sources(evidence, &sources, |_| ())?;
                        carried = current;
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
        no_output: true,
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
