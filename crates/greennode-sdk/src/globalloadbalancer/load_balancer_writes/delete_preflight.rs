use super::*;

pub(super) fn preflight_error(
    error: Box<Error>,
    id: &str,
    evidence: &Evidence,
) -> Failure<DeleteLoadBalancerOutput> {
    let target = AbsenceRoute::global("globalloadbalancer.WriteDetail", "GET", RESOURCE);
    if crate::wire::product::absence::is_not_found_diagnostic(&error) {
        match error.glb_absence_sources(target, &[id]) {
            Ok(Some(sources)) if decide_with_sources(evidence, &sources, |_| ()).is_ok() => {
                return not_sent(crate::wire::product::absence::proven_not_found(
                    DELETE, evidence,
                ));
            }
            Err(refusal) => {
                return not_sent(refusal.map_preflight(*error, |cause| {
                    let mapped = crate::wire::product::absence::keep_not_found_diagnostic(
                        crate::wire::product::operation::unsafe_guard_response(DELETE),
                        &cause,
                        evidence,
                    );
                    mapped.with_cause(cause)
                }));
            }
            _ => {}
        }
        return not_sent(crate::wire::product::absence::keep_not_found_diagnostic(
            crate::wire::product::operation::unsafe_guard_response(DELETE),
            &error,
            evidence,
        ));
    }
    not_sent(*error)
}
