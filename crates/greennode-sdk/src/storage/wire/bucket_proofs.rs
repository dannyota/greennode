use crate::Error;
use crate::wire::product::{absence::envelope_reports_not_found, guard::Guarded, sender::Response};

pub(in crate::storage) const BUCKET_READ: &str = "storage.GetBucket";

pub(in crate::storage) struct BucketAbsent(pub(in crate::storage) Guarded<()>);

impl crate::error::ReceiptDetail for BucketAbsent {}

pub(in crate::storage) struct BucketObservation(pub(in crate::storage) Guarded<()>);

impl crate::error::ReceiptDetail for BucketObservation {}

pub(super) fn envelope_absence(
    id: &str,
    success: Option<bool>,
    code: Option<String>,
    answer: &Response,
) -> Result<Option<Guarded<()>>, Box<Error>> {
    if id != BUCKET_READ || success == Some(true) || !envelope_reports_not_found(code.as_deref()) {
        return Ok(None);
    }
    answer
        .clean_receipt()
        .map(|receipt| receipt.guard(()))
        .transpose()
}

pub(super) fn observe<T>(
    id: &str,
    result: Result<T, Box<Error>>,
    answer: &Response,
) -> Result<T, Box<Error>> {
    match result {
        Err(error) if id == BUCKET_READ && error.receipt_detail::<BucketAbsent>().is_none() => {
            match answer.clean_receipt() {
                Some(receipt) => Err(Box::new(
                    (*error).with_receipt_detail(BucketObservation(receipt.guard(())?)),
                )),
                None => Err(error),
            }
        }
        other => other,
    }
}

pub(super) fn with_absence(
    error: Box<Error>,
    proof: Option<&Guarded<()>>,
    code: &str,
) -> Box<Error> {
    match proof {
        Some(proof) if envelope_reports_not_found(Some(code)) => {
            Box::new((*error).with_receipt_detail(BucketAbsent(proof.clone())))
        }
        _ => error,
    }
}
