use super::{Check, Client, Mutation, Privacy};
use crate::monitor::inventory::get_input;
use crate::monitor::mutation::{SendGuard, WriteError, before_write, maybe_sent, not_sent};
use crate::monitor::wire::check_path_id;
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
};
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};
use http::{Method, StatusCode};
use serde::Serialize;
use std::time::Duration;

const STATUSES: &[StatusCode] = &[
    StatusCode::OK,
    StatusCode::CREATED,
    StatusCode::ACCEPTED,
    StatusCode::NON_AUTHORITATIVE_INFORMATION,
    StatusCode::NO_CONTENT,
    StatusCode::RESET_CONTENT,
    StatusCode::PARTIAL_CONTENT,
];
const PAUSE: Mutation = Mutation {
    discard_ack: true,
    success: STATUSES,
    ..Mutation::standard(
        "monitor.PauseCheck",
        "vmonitor-uptime-manager/v1/uptimes/status/{}",
        &Method::PUT,
    )
};
const RESUME: Mutation = Mutation {
    id: "monitor.ResumeCheck",
    ..PAUSE
};
const ENABLED: &str = "ENABLED";
const DISABLED: &str = "DISABLED";

get_input!(
    /// Selects a check to pause.
    PauseCheckInput,
    /// Check identifier.
    check_id
);
get_input!(
    /// Selects a check to resume.
    ResumeCheckInput,
    /// Check identifier.
    check_id
);

macro_rules! result_toggle {
    ($(#[$meta:meta])* $name:ident)=>{
        $(#[$meta])*
        #[derive(Clone,Serialize)]
        #[serde(rename_all="PascalCase")]
        pub struct $name {
            /// Check whose resulting status was confirmed.
            pub check:Check,
            /// Whether this call sent a toggle to reach the target status.
            pub changed:bool,
        }
        crate::wire::product::output::public_fields!($name { check, changed });
    };
}
result_toggle!(
    /// Result of driving a check to the disabled state.
    PauseCheckOutput
);
result_toggle!(
    /// Result of driving a check to the enabled state.
    ResumeCheckOutput
);

impl Client {
    /// Pauses a check and confirms that its status is disabled.
    pub async fn pause_check(
        &self,
        ctx: &RequestContext,
        input: PauseCheckInput,
    ) -> Result<PauseCheckOutput, Failure<PauseCheckOutput>> {
        crate::wire::product::exit::finish!("monitor.PauseCheck", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            let (check, changed) = self
                .toggle_check(ctx, &PAUSE, &input.check_id, DISABLED)
                .await?;
            Ok(PauseCheckOutput { check, changed })
        }; monitor)
    }
    /// Resumes a check and confirms that its status is enabled.
    pub async fn resume_check(
        &self,
        ctx: &RequestContext,
        input: ResumeCheckInput,
    ) -> Result<ResumeCheckOutput, Failure<ResumeCheckOutput>> {
        crate::wire::product::exit::finish!("monitor.ResumeCheck", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            let (check, changed) = self
                .toggle_check(ctx, &RESUME, &input.check_id, ENABLED)
                .await?;
            Ok(ResumeCheckOutput { check, changed })
        }; monitor)
    }
    async fn toggle_check<T>(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        id: &str,
        target: &str,
    ) -> Result<(Check, bool), Failure<T>> {
        check_path_id(mutation.id, "CheckID", id).map_err(before_write)?;
        let mut evidence = self.write_evidence(ctx, &[id]).map_err(not_sent)?;
        let _guard = self.check_lock(ctx, id).await.map_err(not_sent)?;
        let mut privacy = Privacy::default();
        let (current, preflight) = self
            .toggle_snapshot(
                ctx,
                mutation,
                id,
                &mut evidence,
                &mut privacy,
                (&SourceSet::default(), false),
            )
            .await
            .map_err(not_sent)?;
        if current.status == target {
            return decide_with_sources(&evidence, &preflight, |_| (current, false))
                .map_err(|error| not_sent(*error));
        }
        if ![ENABLED, DISABLED].contains(&current.status.as_str()) {
            let value = &current.status[..current.status.floor_char_boundary(64)];
            let message = format!(
                "monitor: unexpected check status: {id} is {}",
                crate::go_text::go_quote(value)
            );
            let message = if evidence.text_reflects(&message) || privacy.withheld(&message) {
                "monitor: unexpected check status".into()
            } else {
                message
            };
            let error = Error::new(ErrorClass::Api)
                .with_outer_detail(WriteError::UnexpectedStatus)
                .with_outer_detail(message);
            return decide_with_sources(&evidence, &preflight, |_| Err(not_sent(error)))
                .map_err(|error| not_sent(*error))?;
        }
        let result = self
            .mutate_guarded::<T>(
                ctx,
                mutation,
                &[id],
                None,
                &mut evidence,
                SendGuard {
                    sources: Some(&preflight),
                    ..SendGuard::default()
                },
            )
            .await;
        let put_error = match result {
            Ok(_) => None,
            Err(failure) => {
                let refused = failure.write_dispatch() == WriteDispatch::NotSent
                    || failure.error().api_error().is_some_and(|api| {
                        api.observed_status()
                            .is_some_and(|status| (400..500).contains(&status))
                    });
                if refused {
                    return Err(privacy.screen_failure(failure));
                }
                Some(failure.into_parts().0)
            }
        };
        let clock = self.session.clock();
        let mut last_status = String::new();
        let mut last_error = None;
        let mut poll_sources = preflight.clone();
        let mut last_sources = preflight;
        crate::wire::product::guard::guarded_poll!(evidence, for seconds in [0, 1, 2, 4], {
            if seconds > 0 {
                let wait =
                    ctx.child_with_deadline(clock.monotonic_now() + Duration::from_secs(seconds));
                wait.wait(clock).await;
            }
            if let Some(end) = ctx.check(clock) {
                last_error = Some(end.into());
                break;
            }
            let mut required = last_sources.clone();
            required.extend(&poll_sources);
            let found = self
                .toggle_snapshot(ctx, mutation, id, &mut evidence, &mut privacy, (&required, true))
                .await;
            if crate::wire::product::exit::incomplete_evidence() {
                return Err(maybe_sent(Error::new(ErrorClass::InvalidInput)));
            }
            if let Some(end) = ctx.check(clock) {
                last_error = Some(end.into());
                break;
            }
            match found {
                Ok((found, proof)) if found.status == target => {
                    return decide_with_sources(&evidence, &proof, |_| (found, true))
                        .map_err(|error| maybe_sent(*error));
                }
                Ok((found, proof)) => {
                    last_status = found.status;
                    last_error = None;
                    last_sources = proof.clone();
                    poll_sources = proof;
                }
                Err(error) => {
                    let next = self.toggle_continuation(ctx, mutation, id, &error);
                    match next {
                        Ok(Some(Some(sources))) => poll_sources = sources,
                        Ok(Some(None)) => {}
                        Ok(None) => { last_error = Some(error); break; }
                        Err(refusal) => { last_error = Some(*refusal.into_error(error)); break; }
                    }
                    last_error = Some(error);
                }
            }
        });
        last_sources.extend(&poll_sources);
        if let Err(error) = decide_with_sources(&evidence, &last_sources, |_| ()) {
            last_error = Some(*error);
            last_status.clear();
        }
        let status = if last_status.is_empty()
            || evidence.text_reflects(&last_status)
            || privacy.withheld(&last_status)
        {
            "unknown"
        } else {
            &last_status
        };
        let recovery = if target == DISABLED {
            "treat the pause as done and resume later"
        } else {
            "ask a person to check it"
        };
        let message = format!(
            "monitor: check status not confirmed: toggle sent or may have been sent, check still {status}; {recovery}"
        );
        let message = if evidence.text_reflects(&message) || privacy.withheld(&message) {
            "monitor: check status not confirmed".into()
        } else {
            message
        };
        let mut error = Error::new(ErrorClass::Api)
            .with_outer_detail(WriteError::StatusUnconfirmed)
            .with_outer_detail(message);
        for cause in [put_error, last_error].into_iter().flatten() {
            error = error.with_cause(cause);
        }
        Err(maybe_sent(privacy.screen_error(
            error.screen_api(&|text| evidence.text_reflects(text)),
        )))
    }
    fn toggle_continuation(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        id: &str,
        error: &Error,
    ) -> Result<Option<Option<SourceSet>>, crate::error::terminal::LookupFailure> {
        error.check_receipt_refusal()?;
        let route = super::CHECK_ROUTE;
        let Some(base) = self.session.endpoints().monitor.as_ref() else {
            return Ok(None);
        };
        let target = crate::wire::product::operation::RequestTarget::new(
            base,
            mutation.id,
            Method::GET,
            route,
            &[id],
            &[],
        )?;
        if error.no_response_allows(&target, ctx, self.session.clock())? {
            return Ok(Some(None));
        }
        let Some(status) = error
            .api_error()
            .and_then(|api| api.observed_response_status())
            .and_then(|status| StatusCode::from_u16(status).ok())
        else {
            return Ok(None);
        };
        error
            .declared_failure_sources(status, &target, |_| true)
            .map(|source| source.map(Some))
    }
    async fn toggle_snapshot(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        id: &str,
        evidence: &mut Evidence,
        privacy: &mut Privacy,
        sources: (&SourceSet, bool),
    ) -> Result<(Check, SourceSet), Error> {
        let (check, proof) = self
            .read_check_guard(ctx, mutation.id, id, evidence, privacy, sources)
            .await?;
        privacy.validate(mutation, 200, &check, evidence)?;
        if check.id != id {
            return Err(mutation.error(
                Some(200),
                "InvalidResponse",
                "check confirmation did not match the requested identity",
                evidence,
            ));
        }
        Ok((check, proof))
    }
}
