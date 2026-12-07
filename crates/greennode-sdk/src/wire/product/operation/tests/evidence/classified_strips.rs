use super::classified_refusals::{copied_replacement, declared_invalid_response};
use super::*;

type Strip = fn(crate::Error) -> crate::Error;

const STRIPS: [(&str, bool, Strip); 11] = [
    ("remove_absence", true, |mut error| {
        error.remove_absence();
        error
    }),
    ("remove_receipt_details", true, |mut error| {
        error.remove_receipt_details::<crate::wire::product::absence::CleanAbsence>();
        error
    }),
    ("remove_classified_proofs", false, |mut error| {
        error.remove_classified_proofs();
        error
    }),
    ("remove_receipt_handles", false, |mut error| {
        error.remove_receipt_handles();
        error
    }),
    ("remove_private_details", false, |mut error| {
        error.remove_private_details();
        error
    }),
    (
        "without_response_sources",
        false,
        crate::Error::without_response_sources,
    ),
    ("into_terminal", false, crate::Error::into_terminal),
    ("copy_classified", false, |error| error.copy_classified()),
    ("screen_public", false, |error| {
        error.screen_public(&|_| false)
    }),
    ("api_clone_in_a_new_error", false, |error| {
        crate::Error::from_api(error.api_error().unwrap().clone())
    }),
    ("explicit_copy_without_the_proof", false, |error| {
        copied_replacement(
            &error,
            StatusCode::from_u16(error.api_error().unwrap().observed_status().unwrap()).unwrap(),
        )
    }),
];

#[tokio::test]
async fn every_strip_path_refuses_a_declared_provider_invalid_response() {
    for status in [StatusCode::NOT_FOUND, StatusCode::INTERNAL_SERVER_ERROR] {
        for (name, only_not_found, strip) in STRIPS {
            if only_not_found && status != StatusCode::NOT_FOUND {
                continue;
            }
            let declared = declared_invalid_response(status).await;
            assert!(!declared.receipt_refused(), "{name} {status}");
            let stripped = strip(declared);
            assert!(stripped.receipt_refused(), "{name} {status}");
            assert!(stripped.classified_source().is_err(), "{name} {status}");
        }
    }
}
