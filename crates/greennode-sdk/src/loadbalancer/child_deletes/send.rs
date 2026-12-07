use super::*;

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    pub(super) async fn send_child_delete(
        &self,
        ctx: &RequestContext,
        child: &Child<'_>,
        (sources, target_lock, project_slot): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
            &mut Option<String>,
        ),
        evidence: &mut Evidence,
    ) -> Result<crate::wire::product::sender::Response, Failure<()>> {
        let session = &self.session;
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        let project = session
            .require_project_id_with_evidence(ctx, evidence)
            .await
            .map_err(|error| not_sent(evidence.screen_error(*error)))?;
        let project = project_slot.insert(project);
        let path: Vec<_> = std::iter::once(project.as_str())
            .chain(child.ids.iter().map(|(_, id)| *id))
            .collect();
        screen_input(evidence, path.iter().copied()).map_err(|error| not_sent(*error))?;
        let base = session
            .endpoints()
            .vlb
            .as_ref()
            .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let operation = Operation {
            id: child.operation,
            template: child.read.route,
            method: Method::DELETE,
            class: Classification::Write,
            retry: Retry::Repeatable,
            success: &[StatusCode::OK, StatusCode::ACCEPTED],
            cap: 8 << 20,
            allow_recovery: true,
            allow_empty: true,
            no_output: true,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: false,
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: matches!(child.kind, "listener" | "pool"),
            report_redirect: matches!(child.kind, "listener" | "pool"),
            retry_config: retry::Config::default(),
        };
        let result = operation::execute_raw(
            runtime,
            base,
            &operation,
            &Options {
                target_lock,
                failure_rule: super::super::write::busy_rule(),
                ..Options::with_sources(sources)
            },
            &path,
            &[],
            RouteAuth::Bearer(session.bearer_source()),
            Bytes::new(),
            evidence,
        )
        .await;
        let screen = |error: Error| evidence.screen_error(error);
        let reply = result.map_err(|failure| {
            let (error, _, dispatch) = failure.into_parts();
            Failure::new(screen(error), None, dispatch)
        })?;
        let status = reply.status;
        if operation.success.contains(&status) {
            if !operation::opaque_delete(operation.id) {
                reply
                    .check_discarded_acknowledgement(operation.id)
                    .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?;
            }
            return Ok(reply);
        }
        let scoped = matches!(child.kind, "listener" | "pool");
        let classified = reply
            .clean_receipt()
            .and_then(|receipt| super::reply::classified_refusal(child, status, receipt.body()));
        let in_use = if child.kind == "pool" && classified.is_some_and(|value| value.1) {
            reply.clean_receipt().and_then(|receipt| {
                let refusal = PoolInUseRefusal(crate::error::SafeText::new("", &[]));
                let source = receipt
                    .guard_source((), ReceiptClass::Ordinary, evidence)
                    .ok()
                    .and_then(|proof| proof.sources().ok().cloned())?;
                Some((refusal, PoolInUseSource(source)))
            })
        } else {
            None
        };
        reply
            .classify(
                operation.id,
                operation.success,
                (true, false, operation.retry),
                evidence.credentials().is_empty(),
            )
            .map_err(|error| {
                let error = reply.with_absence(*error);
                if let Some(guard) = super::super::write::busy_capture_failure(
                    &reply,
                    &error,
                    evidence,
                    |body, evidence| super::reply::busy_refusal(child, status, body, evidence),
                ) {
                    return Failure::new(*guard, None, WriteDispatch::MayHaveBeenSent);
                }
                let mut error = screen(error);
                if scoped {
                    let code = crate::ApiError::fallback_code(Some(status.as_u16()));
                    let message = if classified.is_some_and(|value| value.0 || value.1) {
                        "decision request refused"
                    } else {
                        "decision request failed"
                    };
                    error = screen(error.with_api_diagnostic(
                        crate::error::SafeText::new(code, &[]),
                        crate::error::SafeText::new(message, &[]),
                    ));
                }
                if let Some((in_use, source)) = in_use {
                    error = child.in_use_refusal(
                        error.with_outer_detail(in_use).with_receipt_detail(source),
                        evidence,
                    );
                }
                Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
            })?;
        Ok(reply)
    }
}
