use super::super::reads::GET_WEB;
use crate::Error;
use crate::wire::product::{
    absence::{AbsenceRoute, CleanRequest},
    evidence::Evidence,
    guard::{ReceiptClass, SourceSet},
    sender::Response,
};

pub(in crate::cdn) fn write_unauthorized_sources(
    error: &Error,
    base: &crate::endpoint::Base,
    call: &super::Call,
    path: &[&str],
) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
    error.check_receipt_refusal()?;
    let target = crate::wire::product::operation::RequestTarget::new(
        base,
        call.id,
        call.method.clone(),
        call.route,
        path,
        &[],
    )?;
    error.declared_failure_sources(http::StatusCode::UNAUTHORIZED, &target, |_| true)
}

struct AbsentDetailSource {
    request: CleanRequest,
    cdn_id: zeroize::Zeroizing<String>,
    sources: SourceSet,
}

impl crate::error::ReceiptDetail for AbsentDetailSource {}

pub(in crate::cdn) fn missing_detail_sources(
    error: &Error,
    operation: &'static str,
    cdn_id: &str,
) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
    if let Some(sources) = error.absence_sources(
        AbsenceRoute::global(operation, "GET", GET_WEB.route),
        &[cdn_id],
    )? {
        return Ok(Some(sources));
    }
    Ok(error
        .receipt_detail::<AbsentDetailSource>()?
        .filter(|proof| {
            proof.request.matches(operation, "GET", GET_WEB.route)
                && proof.cdn_id.as_str() == cdn_id
        })
        .map(|proof| proof.sources.clone()))
}

pub(super) fn attach_absent_detail(
    error: Error,
    reply: &Response,
    path: &[&str],
    evidence: &Evidence,
) -> Error {
    let source = (|| {
        let request = reply.clean_request()?;
        let &[cdn_id] = path else {
            return None;
        };
        let receipt = reply.clean_receipt()?;
        let proof = receipt
            .guard_source((), ReceiptClass::Ordinary, evidence)
            .ok()?;
        let sources = proof.sources().ok()?.clone();
        Some(AbsentDetailSource {
            request,
            cdn_id: zeroize::Zeroizing::new(cdn_id.to_owned()),
            sources,
        })
    })();
    match source {
        Some(source) => error.with_receipt_detail(source),
        None => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorClass;

    #[test]
    fn missing_detail_refuses_terminal_capture_failure() {
        let error = crate::wire::product::operation::unsafe_guard_response("cdn.GetWebAccelerator");
        let result = missing_detail_sources(&error, "cdn.GetWebAccelerator", "cdn-1");
        assert!(result.is_err());
        assert_eq!(error.class(), ErrorClass::Api);
        assert_eq!(error.api_error().unwrap().code(), "InvalidResponse");
    }
}
