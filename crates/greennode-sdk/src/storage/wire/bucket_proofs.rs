use crate::Error;
use crate::wire::product::{
    absence::envelope_reports_not_found,
    evidence::Evidence,
    guard::{ReceiptClass, SourceSet},
    sender::Response,
};

pub(in crate::storage) const BUCKET_READ: &str = "storage.GetBucket";

#[derive(Clone)]
pub(in crate::storage) struct BucketAbsent {
    region: String,
    project: String,
    bucket: String,
    sources: SourceSet,
}

impl crate::error::ReceiptDetail for BucketAbsent {}

impl BucketAbsent {
    pub(in crate::storage) fn sources(
        &self,
        region: &str,
        project: &str,
        bucket: &str,
    ) -> Option<&SourceSet> {
        (self.region == region && self.project == project && self.bucket == bucket)
            .then_some(&self.sources)
    }
}

pub(in crate::storage) struct BucketObservation(pub(in crate::storage) SourceSet);

impl crate::error::ReceiptDetail for BucketObservation {}

pub(in crate::storage) struct EmptyRead(pub(in crate::storage) SourceSet);

impl crate::error::ReceiptDetail for EmptyRead {}

pub(in crate::storage) fn still_deleting(error: &Error) -> bool {
    error
        .api_error()
        .is_some_and(|api| matches!(api.code(), "-1" | "EmptyResponse"))
}

fn source(answer: &Response, evidence: &Evidence) -> Result<Option<SourceSet>, Box<Error>> {
    answer
        .clean_receipt()
        .map(|receipt| {
            let proof = receipt.guard_source((), ReceiptClass::Ordinary, evidence)?;
            proof.sources().cloned()
        })
        .transpose()
}

pub(super) fn envelope_absence(
    id: &str,
    success: Option<bool>,
    code: Option<String>,
    (region, path): (Option<&str>, &[&str]),
    answer: &Response,
    evidence: &Evidence,
) -> Result<Option<BucketAbsent>, Box<Error>> {
    if id != BUCKET_READ || success == Some(true) || !envelope_reports_not_found(code.as_deref()) {
        return Ok(None);
    }
    let (Some(region), [project, bucket]) = (region, path) else {
        return Ok(None);
    };
    Ok(source(answer, evidence)?.map(|sources| BucketAbsent {
        region: region.into(),
        project: (*project).into(),
        bucket: (*bucket).into(),
        sources,
    }))
}

pub(super) fn observe<T>(
    id: &str,
    result: Result<T, Box<Error>>,
    answer: &Response,
    evidence: &Evidence,
) -> Result<T, Box<Error>> {
    match result {
        Err(error) if error.receipt_refused() => Err(error),
        Err(error) if id == BUCKET_READ && still_deleting(&error) => {
            match source(answer, evidence)? {
                Some(sources) => {
                    #[cfg(any(test, feature = "test-support"))]
                    answer.record_projection(&());
                    Err(Box::new(
                        (*error).with_receipt_detail(BucketObservation(sources)),
                    ))
                }
                None => Err(error),
            }
        }
        Err(error) => {
            let receipt = match error.receipt_detail::<BucketAbsent>() {
                Ok(receipt) => receipt,
                Err(_) => return Err(Box::new((*error).into_terminal())),
            };
            if receipt.is_some() {
                #[cfg(any(test, feature = "test-support"))]
                answer.record_projection(&());
            }
            Err(error)
        }
        other => other,
    }
}

pub(super) fn with_empty_source(
    error: Box<Error>,
    answer: &Response,
    evidence: &Evidence,
) -> Result<Box<Error>, Box<Error>> {
    let Some(sources) = source(answer, evidence)? else {
        return Ok(error);
    };
    #[cfg(any(test, feature = "test-support"))]
    answer.record_projection(&());
    Ok(Box::new((*error).with_receipt_detail(EmptyRead(sources))))
}

pub(super) fn with_absence(
    error: Box<Error>,
    proof: Option<&BucketAbsent>,
    code: &str,
) -> Box<Error> {
    match proof {
        Some(proof) if envelope_reports_not_found(Some(code)) => {
            Box::new((*error).with_receipt_detail(proof.clone()))
        }
        _ => error,
    }
}
