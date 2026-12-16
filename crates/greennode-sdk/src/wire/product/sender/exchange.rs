use super::*;

pub(super) struct Evidence {
    pub(super) terminal_guard_redirect: bool,
    pub(super) direct_attempt: bool,
    pub(super) status: Option<http::StatusCode>,
    pub(super) dispatch: crate::WriteDispatch,
    pub(super) sent: SentCredentials,
    pub(super) reflection: SentCredentials,
}

#[allow(clippy::result_large_err)]
pub(in crate::wire::product) async fn run(
    runtime: Runtime<'_>,
    op: &Operation<'_>,
    auth: Auth<'_>,
    request: &Request,
    route_inputs: RouteInputs<'_>,
) -> Result<Response, Failure> {
    let shared = runtime
        .configured_credentials
        .map_or_else(Default::default, SentCredentials::shared_index);
    let session_project =
        crate::discovery::leads_with_session_project(runtime.discovery, route_inputs.path);
    let exchange = Box::pin(async move {
        let dispatch = if matches!(op.class, redirect::Classification::Write) {
            crate::WriteDispatch::NotSent
        } else {
            crate::WriteDispatch::NotAWrite
        };
        let mut evidence = Evidence {
            status: None,
            terminal_guard_redirect: false,
            direct_attempt: false,
            dispatch,
            sent: SentCredentials::default(),
            reflection: runtime.configured_credentials.cloned().unwrap_or_default(),
        };
        let result = Box::pin(run_inner(
            runtime,
            op,
            auth,
            request,
            route_inputs,
            &mut evidence,
        ))
        .await;
        let mut credentials = evidence.reflection;
        credentials.extend(&evidence.sent);
        let observed_write = if route_inputs.subordinate_write {
            super::super::exit::record_subordinate_dispatch(evidence.dispatch)
        } else {
            evidence.dispatch
        };
        super::super::exit::record(&credentials, &evidence.sent, observed_write);
        match result {
            Ok((reply, reflection, answered, budget, original_body)) => {
                Ok(Response::from_exchange(
                    (reply, budget, !matches!(auth, Auth::None), original_body),
                    reflection,
                    credentials,
                    op,
                    (&request.url, session_project),
                    &answered,
                    route_inputs,
                ))
            }
            Err(error) => {
                let no_response = if evidence.status.is_none()
                    && evidence.direct_attempt
                    && matches!(&error, Error::Send(error) if matches!(error.kind(), send::Error::Transport(..)) && error.observed().is_none())
                {
                    route_inputs
                        .failure_rule
                        .filter(|rule| rule.permits_no_response())
                        .and_then(|rule| {
                            route_inputs.descriptor.map(|descriptor| {
                                let identity = super::super::absence::RequestIdentity::new(
                                    descriptor,
                                    &op.method,
                                    (&request.url, route_inputs.path, session_project),
                                    &request.url,
                                    super::super::absence::ClassifiedMode::Opaque,
                                );
                                Box::new(super::super::absence::NoResponseProof::new(
                                    identity, rule,
                                ))
                            })
                        })
                } else {
                    None
                };
                Err(Failure {
                    terminal_guard_redirect: evidence.terminal_guard_redirect,
                    error,
                    status: evidence.status,
                    dispatch: evidence.dispatch,
                    credentials,
                    no_response,
                })
            }
        }
    });
    super::super::exit::scope_with(shared, exchange).await
}
