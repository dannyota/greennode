use super::*;

pub(super) fn preflight_error(
    failure: Failure<()>,
    id: &str,
    evidence: &Evidence,
) -> Failure<super::DeleteServerOutput> {
    let error = failure.into_parts().0;
    if crate::wire::product::absence::is_not_found_diagnostic(&error) {
        if error
            .message_id_absence_sources(super::super::inventory::GET_SERVER_ABSENCE, &[id])
            .is_some_and(|sources| decide_with_sources(evidence, &sources, |_| ()).is_ok())
        {
            return not_sent(crate::wire::product::absence::proven_not_found(
                DELETE.id, evidence,
            ));
        }
        return not_sent(crate::wire::product::operation::unsafe_guard_response(
            DELETE.id,
        ));
    }
    not_sent(error)
}

pub(super) fn write_error<O>(failure: Failure<O>) -> Failure<O> {
    let (error, partial, dispatch) = failure.into_parts();
    let error = if crate::wire::product::absence::is_not_found_diagnostic(&error) {
        crate::wire::product::operation::unsafe_guard_response(DELETE.id)
    } else if error
        .api_error()
        .and_then(crate::ApiError::observed_status)
        .is_some_and(|status| (300..400).contains(&status))
    {
        Error::new(ErrorClass::NotSettled).with_cause(error)
    } else {
        error
    };
    Failure::new(error, partial, dispatch)
}
