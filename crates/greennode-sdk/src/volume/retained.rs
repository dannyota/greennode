use super::inventory::{VOLUME, VOLUME_ABSENCE};
use super::wire::Object;
use super::{Client, path_id};
use crate::wire::product::{
    evidence::Evidence,
    guard::SourceSet,
    operation::{Reflection, RequestTarget},
    options::{FailureRule, Options},
};
use crate::{Error, RequestContext};

pub(crate) enum Retained {
    Present,
    Absent,
    Unreadable,
}

pub(crate) struct RetainedFailure {
    pub(crate) error: Box<Error>,
    pub(crate) read: bool,
}

enum Step {
    Present(SourceSet),
    Read(Box<Error>, SourceSet),
    Verify(Box<Error>),
}

impl Client {
    pub(crate) async fn volume_absence_decision(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<(Retained, SourceSet), RetainedFailure> {
        let verify = |error| RetainedFailure { error, read: false };
        path_id(VOLUME.id, "VolumeID", id).map_err(verify)?;
        let project = self.project(ctx, evidence).await.map_err(verify)?;
        let operation = VOLUME.operation(Reflection::Guard);
        let route = crate::wire::product::decision::Route {
            operation: operation.id,
            method: operation.method.clone(),
            template: operation.template,
            product: "vserver",
            probe_project: true,
            recovery: operation.allow_recovery
                && !matches!(operation.retry, crate::wire::product::redirect::Retry::Once),
        };
        let exchange = crate::wire::product::decision::Exchange::new(
            &self.session,
            ctx,
            route,
            Some(&project),
            sources,
        )
        .and_then(crate::wire::product::decision::Exchange::keeping_probe_failures)
        .map_err(verify)?;
        let rule = http::StatusCode::from_u16(599)
            .ok()
            .and_then(|last| FailureRule::range(http::StatusCode::BAD_REQUEST, last, true))
            .ok_or_else(|| verify(Box::new(Error::new(crate::ErrorClass::InvalidConfig))))?;
        let step = loop {
            let step = async {
                let verified = match exchange.verify(evidence).await {
                    Ok(verified) => verified,
                    Err(error) => return Step::Verify(error),
                };
                let options = Options {
                    failure_rule: Some(rule),
                    ..verified.options()
                };
                let result = self
                    .read_inventory_source(
                        ctx,
                        VOLUME,
                        &[&project, id],
                        evidence,
                        (&options, verified.source()),
                        |raw, names| {
                            Object::parse(raw, names)
                                .map_err(|issue| VOLUME.decode_error(issue))?;
                            Ok(())
                        },
                    )
                    .await;
                match result {
                    Ok(guarded) => match guarded.sources() {
                        Ok(read) => Step::Present(verified.joined(read)),
                        Err(error) => Step::Verify(error),
                    },
                    Err(error) => Step::Read(error, verified.sources().clone()),
                }
            }
            .await;
            match step {
                Step::Read(..) | Step::Verify(_) if exchange.restart() => continue,
                other => break other,
            }
        };
        match step {
            Step::Present(joined) => Ok((Retained::Present, joined)),
            Step::Verify(error) => {
                match crate::wire::product::decision::probe_failure_sources(&error) {
                    Some(probe) => {
                        let mut joined = sources.clone();
                        joined.extend(probe);
                        Ok((Retained::Unreadable, joined))
                    }
                    None => Err(verify(error)),
                }
            }
            Step::Read(error, base) => self.classify_read_failure(ctx, &project, id, error, base),
        }
    }

    fn classify_read_failure(
        &self,
        ctx: &RequestContext,
        project: &str,
        id: &str,
        error: Box<Error>,
        base: SourceSet,
    ) -> Result<(Retained, SourceSet), RetainedFailure> {
        let failed = |error| RetainedFailure { error, read: true };
        let join = |extra: &SourceSet| {
            let mut joined = base.clone();
            joined.extend(extra);
            joined
        };
        match error.message_id_absence_sources(VOLUME_ABSENCE, &[id]) {
            Ok(Some(absence)) => return Ok((Retained::Absent, join(&absence))),
            Ok(None) => {}
            Err(refusal) => return Err(failed(refusal.into_error(*error))),
        }
        let Some(vserver) = self.session.endpoints().vserver.as_ref() else {
            return Err(failed(error));
        };
        let target = match RequestTarget::new(
            vserver,
            VOLUME.id,
            http::Method::GET,
            VOLUME.route,
            &[project, id],
            &[],
        ) {
            Ok(target) => target,
            Err(refusal) => return Err(failed(Box::new((*refusal).with_cause(*error)))),
        };
        match error.no_response_allows(&target, ctx, self.session.clock()) {
            Ok(true) => return Ok((Retained::Unreadable, base)),
            Ok(false) => {}
            Err(refusal) => return Err(failed(refusal.into_error(*error))),
        }
        let Some(status) = error
            .api_error()
            .and_then(crate::ApiError::observed_response_status)
            .and_then(|status| http::StatusCode::from_u16(status).ok())
        else {
            return Err(failed(error));
        };
        match error.declared_failure_sources(status, &target, |_| true) {
            Ok(Some(failure)) => Ok((Retained::Unreadable, join(&failure))),
            Ok(None) => Err(failed(error)),
            Err(refusal) => Err(failed(refusal.into_error(*error))),
        }
    }
}
