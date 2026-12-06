use super::{
    evidence::{Evidence, SentCredentials},
    response::{BodyMatcher, ScanBudget, ScanWriter},
};
use crate::{Error, ErrorClass, Failure, WriteDispatch};
use serde::Serialize;
use std::{cell::RefCell, future::Future};

#[derive(Clone, Default)]
struct Observed {
    public: SentCredentials,
    transport: SentCredentials,
    write: Option<WriteDispatch>,
    subordinate_mutation: bool,
    decision: Option<std::sync::Arc<super::decision::Scope>>,
}

#[cfg(test)]
mod decision_scope_tests;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod flow;
mod receipts;
pub(in crate::wire::product) use receipts::{
    CachedReceipt, ReceiptPool, RetainedReceipt, SourceApproval,
};
pub(crate) use receipts::{ReceiptClass, SourceSet, check_sources};

tokio::task_local! {
    static OBSERVED: RefCell<Observed>;
    static INDEX: super::evidence::SharedIndex;
    static OPERATION: &'static str;
}

pub(crate) async fn with_operation<T>(
    operation: &'static str,
    future: impl Future<Output = T>,
) -> T {
    if operation.is_empty() || OPERATION.try_with(|_| ()).is_ok() {
        future.await
    } else {
        OPERATION.scope(operation, future).await
    }
}

pub(super) fn with_decision<R>(f: impl FnOnce(&super::decision::Scope) -> R) -> Option<R> {
    let scope = OBSERVED
        .try_with(|state| {
            state
                .try_borrow()
                .ok()
                .and_then(|state| state.decision.clone())
        })
        .ok()
        .flatten()?;
    Some(f(&scope))
}

pub(crate) fn current_index() -> Option<super::evidence::SharedIndex> {
    INDEX.try_with(Clone::clone).ok()
}

pub(crate) async fn scope<T>(future: impl Future<Output = T>) -> T {
    scope_with(super::evidence::SharedIndex::default(), Box::pin(future)).await
}

pub(crate) async fn isolated_scope<T>(future: impl Future<Output = T>) -> T {
    INDEX
        .scope(
            super::evidence::SharedIndex::default(),
            OBSERVED.scope(replacement_observed(Observed::default()), future),
        )
        .await
}

pub(crate) fn observe_signed(credentials: &SentCredentials, dispatch: WriteDispatch) {
    record(credentials, credentials, dispatch);
}

fn replacement_observed(state: Observed) -> RefCell<Observed> {
    let decision = OBSERVED
        .try_with(|outer| {
            outer
                .try_borrow()
                .ok()
                .and_then(|outer| outer.decision.clone())
        })
        .ok()
        .flatten();
    RefCell::new(Observed { decision, ..state })
}

fn fresh_observed() -> RefCell<Observed> {
    RefCell::new(Observed {
        decision: Some(std::sync::Arc::default()),
        ..Observed::default()
    })
}

pub(super) async fn scope_with<T>(
    index: super::evidence::SharedIndex,
    future: impl Future<Output = T>,
) -> T {
    if OBSERVED.try_with(|_| ()).is_ok() {
        future.await
    } else {
        let scope = INDEX.scope(index, OBSERVED.scope(fresh_observed(), future));
        #[cfg(any(test, feature = "test-support"))]
        let scope = flow::screening_scope(Box::pin(scope));
        scope.await
    }
}

#[cfg(test)]
pub(crate) async fn admission_attempt_failure_scope<T>(
    attempt: u64,
    future: impl Future<Output = T>,
) -> T {
    scope_with(
        super::evidence::SharedIndex::attempt_failure(attempt),
        future,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn admission_seed_failure_scope<T>(future: impl Future<Output = T>) -> T {
    INDEX
        .scope(
            super::evidence::SharedIndex::seed_failure(),
            OBSERVED.scope(replacement_observed(Observed::default()), future),
        )
        .await
}

#[cfg(any(test, feature = "test-support"))]
#[allow(missing_docs)]
pub async fn matcher_fixture_scope<T>(future: impl Future<Output = T>) -> T {
    let credentials = SentCredentials::matcher_limit_fixture();
    INDEX
        .scope(
            super::evidence::SharedIndex::seeded(),
            OBSERVED.scope(
                replacement_observed(Observed {
                    public: credentials.clone(),
                    transport: credentials.transport_only(),
                    ..Observed::default()
                }),
                async move {
                    assert!(credentials.prepare_matcher().is_some());
                    future.await
                },
            ),
        )
        .await
}

#[cfg(any(test, feature = "test-support"))]
#[allow(missing_docs)]
pub async fn credential_limit_fixture<T>(remaining: usize, future: impl Future<Output = T>) -> T {
    let future = Box::pin(future);
    scope(async move {
        let mut credentials = SentCredentials::default();
        for index in 0..256 - remaining {
            credentials.record(&crate::Secret::new(format!(
                "fixture-credential-{index:03}"
            )));
        }
        assert!(admit_registered(&credentials, false));
        future.await
    })
    .await
}

#[cfg(feature = "test-support")]
#[allow(missing_docs)]
pub async fn exhausted_not_found_fixture(dispatch: WriteDispatch) -> Box<Failure<&'static str>> {
    credential_limit_fixture(
        0,
        verify("", async {
            let earlier = Error::new(ErrorClass::NotFound);
            let credentials = SentCredentials::default();
            record(&credentials, &credentials, dispatch);
            let mut overflow = SentCredentials::default();
            overflow.record(&crate::Secret::new("overflow"));
            assert!(!admit_registered(&overflow, false));
            Err(Failure::new(
                earlier,
                Some("response-derived partial"),
                WriteDispatch::NotAWrite,
            ))
        }),
    )
    .await
    .unwrap_err()
}

#[cfg(feature = "test-support")]
#[allow(missing_docs)]
pub async fn received_refusal_fixture<T>(future: impl Future<Output = T>) -> T {
    scope(async move {
        let mut evidence = Evidence::new();
        evidence.add_issued_secret(&crate::Secret::new("!".repeat(131_073)));
        assert!(incomplete_evidence());
        future.await
    })
    .await
}

pub(super) fn record(public: &SentCredentials, transport: &SentCredentials, write: WriteDispatch) {
    let _ = OBSERVED.try_with(|state| {
        let mut state = state.borrow_mut();
        state.public.extend(public);
        state.transport.extend(transport);
        match (state.write, write) {
            (Some(WriteDispatch::MayHaveBeenSent), _) | (_, WriteDispatch::NotAWrite) => {}
            (_, observed) => state.write = Some(observed),
        }
    });
}

pub(super) fn record_subordinate_dispatch(dispatch: WriteDispatch) -> WriteDispatch {
    if dispatch == WriteDispatch::MayHaveBeenSent {
        let _ = OBSERVED.try_with(|state| state.borrow_mut().subordinate_mutation = true);
    }
    WriteDispatch::NotAWrite
}

pub(crate) fn observe_refused(credentials: &SentCredentials) {
    let _ = OBSERVED.try_with(|state| match state.try_borrow_mut() {
        Ok(mut state) => state.public.extend(credentials),
        Err(_) => invalidate_received(),
    });
}

pub(crate) fn observe_sent(credentials: &SentCredentials) {
    record(credentials, credentials, WriteDispatch::NotAWrite);
}

#[cfg(test)]
pub(crate) fn recorded_exactly(value: &str) -> bool {
    OBSERVED.with(|state| state.borrow().public.contains_exact(value, false))
}

pub(crate) fn admission_exhausted() -> bool {
    current_index().is_some_and(|index| index.exhausted())
}

pub(crate) fn incomplete_evidence() -> bool {
    current_index().is_some_and(|index| index.incomplete())
}

pub(crate) fn invalidate_received() {
    if let Some(index) = current_index() {
        index.invalidate_received();
    }
}

pub(crate) fn close_admission() -> bool {
    current_index().is_none_or(|index| index.close())
}

pub(super) fn admit_local(value: &crate::Secret, source: super::evidence::Source, received: bool) {
    let mut batch = SentCredentials::default();
    batch.record_from(value, source);
    if !admit_registered(&batch, received) {
        observe_refused(&batch);
    }
}

pub(crate) fn admit_registered(batch: &SentCredentials, received: bool) -> bool {
    let shared = current_index().unwrap_or_else(|| batch.shared_index());
    shared.admit(batch, received).is_some()
}

pub(crate) fn admit_received_bearer(
    credentials: &mut SentCredentials,
    bearer: &crate::Secret,
) -> bool {
    let mut batch = SentCredentials::default();
    batch.record_bearer(bearer);
    if !admit_registered(&batch, true) {
        return false;
    }
    credentials.record_bearer(bearer);
    record(&batch, &batch, WriteDispatch::NotAWrite);
    true
}

pub(crate) fn observe_authenticated(
    mut bearer: super::sender::BearerToken,
) -> Result<(), Box<Error>> {
    let mut credentials = SentCredentials::default();
    if let Some(manifest) = bearer.signin_credentials.take() {
        credentials.import_manifest(&manifest)?;
    }
    credentials.record_bearer(&bearer.token.access_token);
    if !admit_registered(&credentials, false) {
        observe_refused(&credentials);
        return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
    }
    observe_sent(&credentials);
    Ok(())
}

pub(crate) fn authenticate_error(error: Error, configured: &SentCredentials) -> Error {
    if admission_exhausted() {
        observe_refused(configured);
        return exhausted_failure::<()>("", Some(error), WriteDispatch::NotAWrite)
            .into_parts()
            .0;
    }
    let mut evidence = Evidence::from_credentials(configured);
    let _ = OBSERVED.try_with(|state| evidence.absorb(&state.borrow().public));
    evidence.screen_public_error(error)
}

pub(super) fn observe_operation_password(slot: super::options::PasswordSlot<'_>) {
    let (super::options::PasswordSlot::DatabaseUser(password)
    | super::options::PasswordSlot::IamUser(password)) = slot;
    record_secret(password);
}

pub(super) fn record_secret(secret: &crate::Secret) {
    let _ = OBSERVED.try_with(|state| state.borrow_mut().public.record(secret));
}

pub(super) fn record_redaction(value: &crate::Secret, derived: bool) {
    let _ = OBSERVED.try_with(|state| state.borrow_mut().public.record_redaction(value, derived));
}

pub(crate) fn bytes_reflect(bytes: &[u8]) -> bool {
    let budget = ScanBudget::new(bytes.len());
    streams_reflect(&[bytes], &budget)
}

pub(crate) fn streams_reflect(streams: &[&[u8]], budget: &ScanBudget) -> bool {
    if incomplete_evidence() {
        return true;
    }
    OBSERVED
        .try_with(|state| {
            let state = state.borrow();
            if state.public.is_empty() {
                return !budget.charge(0);
            }
            let matcher = BodyMatcher::shared(&state.public, budget);
            streams.iter().any(|bytes| matcher.reflects(bytes, false))
        })
        .unwrap_or_else(|_| !budget.charge(0))
}

pub(crate) fn screen_text(text: &str) -> &str {
    if OBSERVED
        .try_with(|state| state.borrow().public.text_reflects(text))
        .unwrap_or(false)
    {
        ""
    } else {
        text
    }
}

pub(crate) fn private_safe(secret: &crate::Secret) -> bool {
    OBSERVED
        .try_with(|state| {
            !state
                .borrow()
                .transport
                .text_reflects(secret.expose_secret())
        })
        .unwrap_or(true)
}

macro_rules! record_origins {
    ($session:expr, $input:ident, $kind:ty; $($field:ident),+ $(,)?) => {{
        #[cfg(any(test, feature = "test-support"))]
        {
            let default: $kind = Default::default();
            $session.record_origin_input(
                &($(&$input.$field,)+),
                Some(&($(&default.$field,)+)),
            );
        }
    }};
}

pub(crate) use record_origins;

macro_rules! record_origins_unset {
    ($session:expr, $input:ident; $($field:ident),+ $(,)?) => {{
        #[cfg(any(test, feature = "test-support"))]
        $session.record_origin_input(&($(&$input.$field,)+), None);
    }};
}

pub(crate) use record_origins_unset;

macro_rules! finish {
    ($operation:literal, $future:expr; monitor) => {
        $crate::wire::product::exit::finish!(
            $operation,
            $crate::wire::product::response::monitor_projection(Box::pin($future))
        )
    };
    ($operation:literal, $future:expr) => {
        $crate::wire::product::exit::verify($operation, $future)
            .await
            .map_err(|failure| *failure)
    };
}

pub(crate) use finish;

fn exhaustion_error(
    public_operation: &'static str,
    earlier: Option<Error>,
    dispatch: WriteDispatch,
) -> Error {
    use crate::{
        ApiError,
        error::{CredentialExhaustion, SafeText},
        monitor::ErrorDetail,
    };

    let quota = earlier.as_ref().is_some_and(|error| {
        error.internal_detail::<ErrorDetail>() == Some(&ErrorDetail::QuotaStatusIncomplete)
    });
    let operation = OPERATION
        .try_with(|operation| *operation)
        .ok()
        .or((!public_operation.is_empty()).then_some(public_operation))
        .unwrap_or_else(|| {
            earlier
                .as_ref()
                .and_then(Error::api_error)
                .map_or("", |api| api.operation())
        });
    let (operation, code, message) = if quota {
        (
            "monitor.GetQuotaStatus",
            "QuotaStatusIncomplete",
            "monitor: quota status incomplete",
        )
    } else {
        (
            operation,
            "InvalidResponse",
            "credential observation failed; response withheld",
        )
    };
    let api = ApiError::without_fallback(
        operation,
        None,
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        false,
    );
    let api = Error::from_api(if quota {
        api
    } else {
        api.with_request_cause(SafeText::new("network request failed", &[]))
    });
    let decided = earlier.as_ref().map(Error::class).filter(|class| {
        matches!(
            class,
            ErrorClass::Failed | ErrorClass::PriceAboveMax | ErrorClass::Unpriced
        )
    });
    let error = if quota {
        api.with_outer_detail(ErrorDetail::QuotaStatusIncomplete)
    } else if let Some(class) = decided {
        Error::new(class).with_cause(api)
    } else if let Some(pending) = earlier.filter(|error| {
        dispatch == WriteDispatch::MayHaveBeenSent && error.has_class(ErrorClass::NotSettled)
    }) {
        Error::new(ErrorClass::NotSettled).with_cause(api.with_cause(pending))
    } else if dispatch == WriteDispatch::MayHaveBeenSent {
        Error::new(ErrorClass::NotSettled).with_cause(api)
    } else {
        api
    };
    error.with_private_detail(CredentialExhaustion)
}

fn with_refusal_screen<T>(
    budget: &ScanBudget,
    screen: impl FnOnce(&dyn Fn(&[u8]) -> bool) -> T,
) -> T {
    let Some(admitted) =
        current_index().and_then(|index| BodyMatcher::admitted_selection(index, budget))
    else {
        return screen(&|_| true);
    };
    let Ok(refused) = OBSERVED.try_with(|state| state.borrow().public.refused_credentials()) else {
        return screen(&|_| true);
    };
    let admitted = BodyMatcher::from_selection(admitted, budget);
    let rejected = BodyMatcher::for_receipt(&refused, budget);
    screen(&|bytes| {
        admitted.reflects(bytes, false) || (!refused.is_empty() && rejected.reflects(bytes, false))
    })
}

fn revocation_failure<T>(
    public_operation: &'static str,
    earlier: Option<Error>,
    dispatch: WriteDispatch,
) -> Failure<T> {
    if let Some(pending) = earlier.filter(|error| {
        dispatch == WriteDispatch::MayHaveBeenSent && error.has_class(ErrorClass::NotSettled)
    }) {
        return screen_refusal(pending, dispatch);
    }
    let operation = OPERATION
        .try_with(|operation| *operation)
        .ok()
        .or((!public_operation.is_empty()).then_some(public_operation))
        .unwrap_or("");
    let error = super::operation::unsafe_guard_response(operation);
    let error = if dispatch == WriteDispatch::MayHaveBeenSent {
        Error::new(ErrorClass::NotSettled).with_cause(error)
    } else {
        error
    };
    screen_refusal(error, dispatch)
}

fn exhausted_failure<T>(
    operation: &'static str,
    earlier: Option<Error>,
    dispatch: WriteDispatch,
) -> Failure<T> {
    screen_refusal(exhaustion_error(operation, earlier, dispatch), dispatch)
}

fn screen_refusal<T>(error: Error, dispatch: WriteDispatch) -> Failure<T> {
    let budget = ScanBudget::new(0);
    with_refusal_screen(&budget, |reflects| {
        let diagnostic = |text: &str| !budget.credit(text.len()) || reflects(text.as_bytes());
        budget.with_debug(|| {
            Failure::new(error, None, dispatch).screen_exit(
                |error| error.screen_public(&diagnostic),
                |_| true,
                |_| true,
                diagnostic,
            )
        })
    })
}

pub(crate) fn refusal_diagnostic_reflects(bytes: &[u8]) -> bool {
    with_refusal_screen(&ScanBudget::new(bytes.len()), |reflects| reflects(bytes))
}

pub(crate) fn verify<T: Serialize + super::output::PublicOutput>(
    operation: &'static str,
    future: impl Future<Output = Result<T, Failure<T>>>,
) -> impl Future<Output = Result<T, Box<Failure<T>>>> {
    verify_with_completed_error(operation, future, Error::new)
}

pub(crate) fn verify_with_completed_error<T: Serialize + super::output::PublicOutput>(
    operation: &'static str,
    future: impl Future<Output = Result<T, Failure<T>>>,
    completed_error: fn(ErrorClass) -> Error,
) -> impl Future<Output = Result<T, Box<Failure<T>>>> {
    let future = Box::pin(future);
    async move {
        let outer = current_index().is_none();
        scope(async move {
            let result = future.await;
            let state = OBSERVED.with(|state| state.borrow().clone());
            let dispatch = match &result {
                Err(failure) if failure.write_dispatch() == WriteDispatch::MayHaveBeenSent => {
                    WriteDispatch::MayHaveBeenSent
                }
                Err(failure) if state.write.is_none() => failure.write_dispatch(),
                _ => state.write.unwrap_or(WriteDispatch::NotAWrite),
            };
            let completed = result.is_ok();
            let revoked = super::decision::revoked();
            let refused = |earlier: Option<Error>| {
                if revoked {
                    let dispatch = if state.subordinate_mutation {
                        WriteDispatch::MayHaveBeenSent
                    } else {
                        dispatch
                    };
                    return Err(Box::new(revocation_failure(operation, earlier, dispatch)));
                }
                if admission_exhausted() {
                    let dispatch = if state.subordinate_mutation {
                        WriteDispatch::MayHaveBeenSent
                    } else {
                        dispatch
                    };
                    return Err(Box::new(exhausted_failure(operation, earlier, dispatch)));
                }
                if let Some(pending) = earlier.filter(|error| {
                    dispatch == WriteDispatch::MayHaveBeenSent
                        && error.has_class(ErrorClass::NotSettled)
                }) {
                    return Err(Box::new(screen_refusal(pending, dispatch)));
                }
                let error = if completed {
                    completed_error(ErrorClass::InvalidInput)
                } else {
                    Error::new(ErrorClass::InvalidInput)
                };
                Err(Box::new(Failure::new(error, None, dispatch)))
            };
            let index = current_index();
            if revoked
                || admission_exhausted()
                || (!state.public.is_empty() && state.public.prepare_matcher().is_none())
            {
                if outer {
                    close_admission();
                }
                return refused(result.err().map(|failure| failure.into_parts().0));
            }
            let generation = index
                .as_ref()
                .and_then(super::evidence::SharedIndex::generation);
            let finish = |result: Result<T, Box<Failure<T>>>| {
                let approved = index.as_ref().is_some_and(|index| {
                    if outer {
                        index.close_at(generation)
                    } else {
                        generation.is_some_and(|generation| index.released(generation))
                    }
                });
                if approved {
                    result
                } else {
                    refused(result.err().map(|failure| failure.into_parts().0))
                }
            };
            if state.public.is_empty() {
                return finish(result.map_err(|failure| {
                    Box::new(failure.screen_exit(
                        Error::without_response_sources,
                        |_| false,
                        |_| false,
                        |_| false,
                    ))
                }));
            }
            let evidence = Evidence::from_credentials(&state.public);
            let budget = ScanBudget::new(0);
            let matched = BodyMatcher::shared(&state.public, &budget);
            let transport = BodyMatcher::shared(&state.transport, &budget);
            let reflected = |output: &T| {
                output.public_reflects(&super::output::FieldScan::shared(&evidence, &budget), false)
                    || evidence.serialized_with_budget(output, &budget)
                    || [false, true].into_iter().any(|alternate| {
                        use std::fmt::Write;
                        let mut writer = ScanWriter::new(&budget);
                        let formatted = budget.with_debug(|| {
                            if alternate {
                                write!(writer, "{output:#?}")
                            } else {
                                write!(writer, "{output:?}")
                            }
                        });
                        formatted.is_err() || matched.reflects(writer.bytes(), false)
                    })
            };
            let diagnostic =
                |text: &str| !budget.credit(text.len()) || matched.reflects(text.as_bytes(), false);
            let result = match result {
                Ok(output) if !reflected(&output) => return finish(Ok(output)),
                Ok(_) => Failure::new(completed_error(ErrorClass::Api), None, dispatch),
                Err(failure) => failure,
            };
            let failure = budget.with_debug(|| {
                result.screen_exit(
                    |error| error.without_response_sources().screen_public(&diagnostic),
                    reflected,
                    |secret| {
                        let value = secret.expose_secret();
                        !budget.credit(value.len()) || transport.reflects(value.as_bytes(), false)
                    },
                    |text| matched.reflects(text.as_bytes(), false),
                )
            });
            finish(Err(Box::new(failure)))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn credential_exhaustion_screens_admitted_values_that_never_left_the_client() {
        credential_limit_fixture(1, async {
            let mut evidence = Evidence::new();
            evidence.add_diagnostic_redaction(&crate::Secret::new("local-canary"), false);
            let overflow = SentCredentials::for_test(vec![crate::Secret::new("overflow")]);
            assert!(admit_registered(&overflow, false));
            let too_many = SentCredentials::for_test(vec![crate::Secret::new("too-many")]);
            assert!(!admit_registered(&too_many, false));
            assert!(close_admission());
            assert!(refusal_diagnostic_reflects(b"local-canary"));
            assert!(!refusal_diagnostic_reflects(b"ordinary diagnostic"));
        })
        .await;
    }

    #[tokio::test]
    async fn credential_exhaustion_preserves_a_decided_write_failure() {
        let failure = credential_limit_fixture(
            0,
            verify("", async {
                let decided = Error::new(ErrorClass::Failed);
                let overflow = SentCredentials::for_test(vec![crate::Secret::new("overflow")]);
                assert!(!admit_registered(&overflow, false));
                Err(Failure::new(
                    decided,
                    Some("response-derived partial"),
                    WriteDispatch::MayHaveBeenSent,
                ))
            }),
        )
        .await
        .unwrap_err();
        assert!(failure.error().has_identity(ErrorClass::Failed));
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.partial().is_none());
    }

    #[tokio::test]
    async fn pending_write_guidance_survives_exhaustion_and_screens_refused_credentials() {
        for (credential, retained) in [("unrelated-to-guidance", true), ("reconcile", false)] {
            let failure = credential_limit_fixture(
                0,
                verify("test.Write", async {
                    let pending = Error::new(ErrorClass::NotSettled)
                        .with_outer_detail("reconcile before another write".to_owned());
                    let overflow = SentCredentials::for_test(vec![crate::Secret::new(credential)]);
                    assert!(!admit_registered(&overflow, false));
                    observe_refused(&overflow);
                    Err::<(), _>(Failure::new(pending, None, WriteDispatch::MayHaveBeenSent))
                }),
            )
            .await
            .unwrap_err();
            assert!(failure.error().has_class(ErrorClass::NotSettled));
            assert!(failure.error().is_credential_exhaustion());
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(
                failure
                    .error()
                    .detail::<String>()
                    .is_some_and(|text| text == "reconcile before another write"),
                retained
            );
            if !retained {
                assert!(!failure.error().to_string().contains(credential));
            }
        }
    }

    #[tokio::test]
    async fn pending_write_survives_indeterminate_screening() {
        let failure = verify("test.Write", async {
            assert!(close_admission());
            Err::<(), _>(Failure::new(
                Error::new(ErrorClass::NotSettled)
                    .with_outer_detail("reconcile before another write".to_owned()),
                None,
                WriteDispatch::MayHaveBeenSent,
            ))
        })
        .await
        .unwrap_err();
        assert!(failure.error().has_class(ErrorClass::NotSettled));
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.partial().is_none());
        assert!(
            failure
                .error()
                .detail::<String>()
                .is_none_or(String::is_empty)
        );
    }

    #[tokio::test]
    async fn final_failure_debug_uses_the_decisions_render_meter() {
        use std::{
            future::Future,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
            task::Poll,
        };
        let outer = Arc::new(AtomicUsize::new(0));
        let observed = outer.clone();
        let mut result = std::pin::pin!(verify("", async {
            let credentials =
                SentCredentials::for_test(vec![crate::Secret::new("synthetic-secret")]);
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Err::<(), _>(Failure::new(
                Error::new(ErrorClass::Api),
                None,
                WriteDispatch::NotAWrite,
            ))
        }));
        std::future::poll_fn(|cx| {
            let count = observed.clone();
            let finished = Error::with_render_meter(
                move |_| {
                    count.fetch_add(1, Ordering::Relaxed);
                    true
                },
                || result.as_mut().poll(cx),
            );
            assert!(matches!(finished, Poll::Ready(Err(_))));
            Poll::Ready(())
        })
        .await;
        assert_eq!(outer.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn public_product_methods_have_a_screened_exit() {
        use std::{collections::BTreeMap, path::Path};

        type Names = BTreeMap<String, &'static str>;
        const PRODUCT: &str = "crate::wire::product::exit::finish!(";
        const SIGNED: &str = "crate::wire::s3::finish(";

        fn check_name<'a>(
            service: &str,
            method: &str,
            args: &'a str,
            names: &mut Names,
        ) -> &'a str {
            let (name, rest) = args
                .trim_start()
                .strip_prefix('"')
                .and_then(|args| args.split_once('"'))
                .unwrap_or_else(|| panic!("{service}.{method} must pass a literal operation name"));
            let remaining = rest
                .trim_start()
                .strip_prefix(',')
                .unwrap_or_else(|| panic!("{service}.{method}"));
            let key = format!("{service}.{}", method.replace('_', ""));
            let expected = names.remove(&key).unwrap_or_else(|| {
                panic!("missing public operation fixture for {service}.{method}")
            });
            assert_eq!(name, expected, "{service}.{method}");
            remaining.trim_start()
        }

        fn check(root: &Path, path: &Path, names: &mut Names) {
            for entry in std::fs::read_dir(path).unwrap() {
                let entry = entry.unwrap();
                let file = entry.path();
                if file.is_dir() {
                    if !matches!(
                        file.file_name().and_then(std::ffi::OsStr::to_str),
                        Some("config" | "wire")
                    ) {
                        check(root, &file, names);
                    }
                    continue;
                }
                if file.extension().and_then(std::ffi::OsStr::to_str) != Some("rs")
                    || matches!(
                        file.file_name().and_then(std::ffi::OsStr::to_str),
                        Some("context.rs" | "testing.rs")
                    )
                {
                    continue;
                }
                let service = file
                    .strip_prefix(root)
                    .unwrap()
                    .iter()
                    .next()
                    .unwrap()
                    .to_str()
                    .unwrap();
                let source = std::fs::read_to_string(&file).unwrap();
                let mut generators = std::collections::BTreeSet::new();
                for (offset, prefix) in source.match_indices("pub async fn ") {
                    let (signature, body) =
                        source[offset + prefix.len()..].split_once('{').unwrap();
                    let method = signature.split_once('(').unwrap().0;
                    let body = body.trim_start();
                    if method == "discard_after_delivery_failure" {
                        continue;
                    }
                    let signed = file
                        .parent()
                        .is_some_and(|dir| dir.ends_with("storage/object"));
                    if signed && method == "next_chunk" {
                        assert!(body.starts_with("self.next_screened_chunk("));
                        continue;
                    }
                    let args = body
                        .strip_prefix(if signed { SIGNED } else { PRODUCT })
                        .unwrap_or_else(|| {
                            panic!("{}: {method} must use a screened exit", file.display())
                        });
                    if method == "$method" {
                        assert!(
                            args.trim_start()
                                .strip_prefix("$public_name,")
                                .is_some_and(|body| body.trim_start().starts_with("async {")),
                            "{}: generated exit must pass its operation name",
                            file.display()
                        );
                        let template = source[..offset].rsplit_once("macro_rules! ").unwrap().1;
                        let generator = template.split_once('{').unwrap().0.trim();
                        generators.insert(generator);
                    } else {
                        let body = check_name(service, method, args, names);
                        assert!(
                            signed || body.starts_with("async {"),
                            "{service}.{method} must screen its body"
                        );
                    }
                }
                for generator in generators {
                    let invocation = format!("{generator}!(");
                    let mut lines = source.lines();
                    while let Some(line) = lines.next() {
                        let Some(args) = line.trim_start().strip_prefix(&invocation) else {
                            continue;
                        };
                        if args.starts_with('@') {
                            continue;
                        }
                        let mut args = std::iter::once(args)
                            .chain(lines.clone())
                            .map(str::trim)
                            .filter(|line| !line.is_empty() && !line.starts_with("///"));
                        let (method, rest) = args.next().unwrap().split_once(',').unwrap();
                        let name = if rest.trim().is_empty() {
                            args.next().unwrap()
                        } else {
                            rest
                        };
                        check_name(service, method.trim(), name, names);
                    }
                }
            }
        }

        let mut names = Names::new();
        for operation in include_str!("../../../tests/fixtures/public-operations-v1.8.6.txt")
            .lines()
            .chain(["storage.AttachForDelivery"])
        {
            let key = crate::go_text::go_lower(operation);
            assert!(
                names.insert(key, operation).is_none(),
                "duplicate fixture {operation}"
            );
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        check(&root, &root, &mut names);
        assert!(names.is_empty(), "missing named SDK exits: {names:?}");
    }

    #[tokio::test]
    async fn output_screening_refuses_when_its_work_budget_is_exhausted() {
        let credentials = super::super::response::budget_test_credentials();
        let field = "a".repeat(80);
        let clean = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(vec![field.clone()])
        });
        assert!(clean.is_ok());
        let exhausted = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(vec![field; 1024])
        });
        assert!(exhausted.is_err());
    }

    #[tokio::test]
    async fn error_exit_checks_display_and_final_diagnostic_values() {
        use crate::error::SafeText;
        let credentials = SentCredentials::for_test(
            [
                "greennode: Cancelled",
                "403)",
                "billing.CreateBudget",
                "context canceled",
            ]
            .into_iter()
            .map(crate::Secret::new)
            .collect(),
        );
        let failure = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotSent);
            let cause = Error::from_api(crate::ApiError::new(
                "billing.CreateBudget",
                Some(403),
                SafeText::new("Forbidden", &[]),
                SafeText::new("permission denied (403)", &[]),
                false,
            ));
            let error = Error::from(crate::ContextEnd::Cancelled)
                .with_detail(crate::RecoveryAdvice::new(
                    "lookup failed: context canceled",
                ))
                .with_cause(cause);
            Err::<(), _>(Failure::new(error, None, WriteDispatch::NotSent))
        })
        .unwrap_err();
        let error = failure.error();
        assert!(error.to_string() == "request failed");
        assert!(error.has_identity(ErrorClass::Cancelled));
        assert!(error.has_class(ErrorClass::PermissionDenied));
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        let api = error.api_error().unwrap();
        assert!(api.operation().is_empty());
        assert!(api.message().is_empty());
        assert_eq!(api.status(), Some(403));
        assert!(
            error
                .detail::<crate::RecoveryAdvice>()
                .unwrap()
                .message()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn error_exit_withholds_a_reflecting_display_fallback() {
        let credentials = SentCredentials::for_test(
            ["greennode: Api", "request failed"]
                .into_iter()
                .map(crate::Secret::new)
                .collect(),
        );
        let failure = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Err::<(), _>(Failure::new(
                Error::new(ErrorClass::Api),
                None,
                WriteDispatch::NotAWrite,
            ))
        })
        .unwrap_err();
        assert!(failure.error().to_string().is_empty());
    }

    #[tokio::test]
    async fn failure_debug_and_typed_arithmetic_detail_do_not_reflect() {
        let credentials = SentCredentials::for_test(
            [
                "class: EstimateOverflow",
                "write_dispatch: NotSent",
                "multiplication",
                "toy-item",
            ]
            .into_iter()
            .map(crate::Secret::new)
            .collect(),
        );
        let failure = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotSent);
            Err::<(), _>(Failure::new(
                Error::new(ErrorClass::EstimateOverflow).with_detail(
                    crate::pricing::EstimateArithmeticError {
                        stage: "multiplication",
                        item_key: "toy-item".into(),
                    },
                ),
                None,
                WriteDispatch::NotSent,
            ))
        })
        .unwrap_err();
        let error = failure.error();
        assert!(error.has_identity(ErrorClass::EstimateOverflow));
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        for rendered in [
            format!("{error:?}"),
            format!("{error:#?}"),
            format!("{failure:?}"),
            format!("{failure:#?}"),
        ] {
            assert!(!credentials.text_reflects(&rendered));
        }
        if let Some(detail) = error.detail::<crate::pricing::EstimateArithmeticError>() {
            assert!(!credentials.text_reflects(detail.stage));
            assert!(!credentials.text_reflects(&detail.item_key));
        }
    }

    #[tokio::test]
    async fn exit_verifies_debug_of_both_success_and_partial() {
        use crate::portal::UserInfo;
        let credentials =
            SentCredentials::for_test(vec![crate::Secret::new("UserInfo([REDACTED])")]);
        let success = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(UserInfo::default())
        });
        assert!(success.is_err());
        let failure = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Err::<UserInfo, _>(Failure::new(
                Error::new(ErrorClass::Api),
                Some(UserInfo::default()),
                WriteDispatch::NotAWrite,
            ))
        })
        .unwrap_err();
        assert!(failure.partial().is_none());
    }

    #[tokio::test]
    async fn macro_models_and_generic_outputs_keep_the_screened_debug_spelling() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("193")]);
        let result = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(crate::PagedList {
                items: vec![crate::globalloadbalancer::RegionalPackage {
                    id: 403,
                    ..Default::default()
                }],
                page: 403,
                page_size: 1,
                total_page: 1,
                total_item: 1,
            })
        })
        .unwrap();
        assert!(format!("{result:?}").contains("id: 403"));
        assert!(format!("{result:?}").contains("page: 403"));
        assert!(format!("{result:x?}") == format!("{result:?}"));
        assert!(format!("{result:+16x?}") == format!("{result:?}"));
        assert!(format!("{result:#X?}") == format!("{result:#?}"));
        assert!(format!("{:x?}", result.items[0]) == format!("{:?}", result.items[0]));
    }

    #[tokio::test]
    async fn integer_id_allows_a_bearer_matching_only_the_float_spelling() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("403.0")]);
        let integer = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(crate::globalloadbalancer::RegionalPackage {
                id: 403,
                ..Default::default()
            })
        });
        assert!(integer.is_ok());
        let float = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(crate::billing::Resource {
                cost: Some(403.0),
                ..Default::default()
            })
        });
        assert!(float.is_err());
    }

    #[test]
    fn public_form_fields_do_not_use_caller_debug_flags() {
        fn check(value: impl std::fmt::Debug) {
            assert!(format!("{value:x?}") == format!("{value:?}"));
            assert!(format!("{value:06x?}") == format!("{value:?}"));
        }
        let zone = crate::dns::HostedZone {
            count_records: crate::dns::Field::Value(403_i64),
            ..Default::default()
        };
        check(zone.count_records);
        check(zone);
        check(crate::cdn::Field::Value(403_i64));
        check(crate::monitor::ResponseField::Value(403_i64));
    }

    #[tokio::test]
    async fn foreign_http_status_is_not_a_public_detail() {
        for (marker, exposed) in [("000193", true), ("403", false)] {
            let credentials = SentCredentials::for_test(vec![crate::Secret::new(marker)]);
            let failure = finish!("", async {
                record(&credentials, &credentials, WriteDispatch::NotAWrite);
                Err::<(), _>(Failure::new(
                    Error::new(ErrorClass::PermissionDenied)
                        .with_http_status(http::StatusCode::FORBIDDEN),
                    None,
                    WriteDispatch::NotAWrite,
                ))
            })
            .unwrap_err();
            assert!(failure.error().has_class(ErrorClass::PermissionDenied));
            assert!(failure.error().detail::<http::StatusCode>().is_none());
            let status = failure.error().detail::<crate::HttpStatus>();
            assert_eq!(status.is_some(), exposed);
            if let Some(status) = status {
                assert_eq!(status.as_u16(), 403);
                assert_eq!(format!("{status:06x?}"), "403");
                assert_eq!(format!("{status:Z>6?}"), "403");
            }
        }
    }

    #[tokio::test]
    async fn debug_caller_flags_cannot_reformat_a_screened_status() {
        use crate::error::SafeText;
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("193")]);
        let failure = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            let error = Error::from_api(crate::ApiError::new(
                "test",
                Some(403),
                SafeText::new("", &[]),
                SafeText::new("", &[]),
                false,
            ));
            Err::<(), _>(Failure::new(error, None, WriteDispatch::NotAWrite))
        })
        .unwrap_err();
        let api = failure.error().api_error().unwrap();
        assert_eq!(api.status(), Some(403));
        let neutral = format!("{api:?}");
        assert!(neutral.contains("403"));
        assert_eq!(format!("{api:x?}"), neutral);
        assert_eq!(format!("{api:+16X?}"), neutral);
    }

    #[tokio::test]
    async fn nested_public_error_formatters_are_screened() {
        let credentials = SentCredentials::for_test(
            ["ApiError {", "LoginError {", "ServiceAccountLoginError {"]
                .into_iter()
                .map(crate::Secret::new)
                .collect(),
        );
        let failure = finish!("", async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            use crate::error::SafeText;
            let error = Error::from_api(crate::ApiError::new(
                "test",
                Some(503),
                SafeText::new("", &[]),
                SafeText::new("", &[]),
                false,
            ))
            .with_login(crate::LoginError::new("signin page", Some(401), false))
            .with_service_login(crate::ServiceAccountLoginError::new(
                "token exchange",
                Some(403),
            ));
            Err::<(), _>(Failure::new(error, None, WriteDispatch::NotAWrite))
        })
        .unwrap_err();
        let error = failure.error();
        let api = error.api_error().unwrap();
        let login = error.login_error().unwrap();
        let service = error.service_account_login_error().unwrap();
        for formatted in [
            format!("{api:?}"),
            format!("{login:?}"),
            format!("{service:?}"),
            format!("{api:#?}"),
            format!("{login:#?}"),
            format!("{service:#?}"),
        ] {
            assert!(!credentials.text_reflects(&formatted));
        }
        assert_eq!(api.status(), Some(503));
    }

    #[tokio::test]
    async fn joined_futures_contribute_evidence_before_finishing() {
        let result = finish!("", async {
            let (value, ()) = tokio::join!(async { "toy-final" }, async {
                let mut credentials = SentCredentials::default();
                credentials.record(&crate::Secret::new("toy-final"));
                record(&credentials, &credentials, WriteDispatch::NotAWrite);
            });
            Ok(value)
        });
        assert!(result.is_err());
    }
}
