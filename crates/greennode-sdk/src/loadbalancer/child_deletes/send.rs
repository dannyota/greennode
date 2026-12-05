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
        (sources, target_lock): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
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
        let classified =
            if scoped && matches!(status, StatusCode::BAD_REQUEST | StatusCode::CONFLICT) {
                reply.clean_receipt().and_then(|receipt| {
                    #[derive(serde::Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Refusal {
                        message: String,
                    }
                    if receipt.body().len() > 4096 || std::str::from_utf8(receipt.body()).is_err() {
                        return None;
                    }
                    let refusal: Refusal =
                        crate::wire::product::lossy::from_slice(receipt.body()).ok()?;
                    let message = crate::go_text::go_lower(refusal.message.trim());
                    let parent = crate::go_text::go_lower(child.load_balancer);
                    let id = crate::go_text::go_lower(child.id);
                    let parent_busy = ["not ready", "updating", "creating", "deleting"]
                        .iter()
                        .any(|state| message == format!("load balancer id {parent} is {state}"));
                    let child_busy = if child.kind == "listener" {
                        message == format!("listener id {id} is not ready")
                    } else {
                        message == format!("pool id {id} is updating")
                    };
                    Some((
                        parent_busy || child_busy,
                        message.contains("is used in listener"),
                    ))
                })
            } else {
                None
            };
        let busy = if status.is_client_error()
            && (!scoped || classified.is_some_and(|value| value.0 && !value.1))
        {
            reply
                .clean_receipt()
                .map(|receipt| {
                    BusyRefusal::from_receipt(receipt, evidence, |message| {
                        message_has_phrase(
                            message,
                            &[
                                b"is not ready",
                                b"is updating",
                                b"is creating",
                                b"is deleting",
                            ],
                        )
                    })
                })
                .transpose()
                .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?
                .flatten()
        } else {
            None
        };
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
                let mut error = screen(reply.with_absence(*error));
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
                if let Some(busy) = busy {
                    error = error.with_receipt_detail(busy);
                }
                Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
            })?;
        Ok(reply)
    }
}
