use super::*;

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
            Ok((reply, reflection, answered, budget)) => Ok(Response::from_exchange(
                (reply, budget, !matches!(auth, Auth::None)),
                reflection,
                credentials,
                op,
                (&request.url, session_project),
                &answered,
                route_inputs,
            )),
            Err(error) => Err(Failure {
                terminal_guard_redirect: evidence.terminal_guard_redirect,
                error,
                status: evidence.status,
                dispatch: evidence.dispatch,
                credentials,
            }),
        }
    });
    super::super::exit::scope_with(shared, exchange).await
}
