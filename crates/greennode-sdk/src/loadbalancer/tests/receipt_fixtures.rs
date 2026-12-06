use super::*;
use crate::{CredentialsProvider, Error, RequestContext, Token};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct RotatingBearer {
    attempts: AtomicUsize,
    rotates_at: usize,
    late: &'static str,
}

impl CredentialsProvider for RotatingBearer {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        let token = if self.attempts.fetch_add(1, Ordering::Relaxed) >= self.rotates_at {
            self.late
        } else {
            "initial-bearer"
        };
        Box::pin(async move { Ok(Token::new(Secret::new(token), None)) })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

pub(super) fn rotating_client(server: &Server, rotates_at: usize) -> Client {
    rotating_client_with_late(server, rotates_at, "confirmation-bearer")
}

pub(super) fn rotating_client_with_late(
    server: &Server,
    rotates_at: usize,
    late: &'static str,
) -> Client {
    let clock = crate::testing::clock_advancing_on_sleep(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        std::time::Duration::from_secs(5),
    );
    client_with_options(
        server,
        CANARY,
        ConfigOptions::default()
            .with_credentials_provider(Arc::new(RotatingBearer {
                attempts: 0.into(),
                rotates_at,
                late,
            }))
            .with_clock(Arc::new(clock)),
    )
}

#[tokio::test]
async fn credential_exhaustion_names_list_pools() {
    let server = Server::start(vec![]);
    let client = client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let failure = crate::wire::product::exit::credential_limit_fixture(
        0,
        Box::pin(client.list_pools(
            &ctx,
            ListPoolsInput {
                load_balancer_id: "lb-1".into(),
            },
        )),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 0);
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotAWrite);
    assert!(failure.error().is_credential_exhaustion());
    assert!(failure.partial().is_none());
    assert_eq!(
        failure.error().api_error().unwrap().operation(),
        "loadbalancer.ListPools"
    );
}

pub(super) async fn with_retained_receipts<T>(count: usize, work: impl Future<Output = T>) -> T {
    crate::wire::product::exit::scope(async {
        let retained = crate::wire::product::evidence::Evidence::new();
        let _kept: Vec<_> = (0..count)
            .filter_map(|_| retained.retain_test_receipt("test.guard", b"{}"))
            .collect();
        work.await
    })
    .await
}

pub(super) fn assert_guard_mapping<T>(failure: &crate::Failure<T>, class: ErrorClass) {
    let error = failure.error();
    assert_eq!(error.class(), class);
    let api = error.api_error().unwrap();
    assert_eq!(api.code(), "InvalidResponse");
    assert_eq!(api.status(), None);
    assert_eq!(api.message(), "response failed validation; body withheld");
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
}

pub(super) fn assert_conflict_mapping<T>(failure: &crate::Failure<T>, message: &str) {
    let error = failure.error();
    assert_eq!(error.class(), ErrorClass::Api);
    let api = error.api_error().unwrap();
    assert_eq!(api.code(), "Conflict");
    assert_eq!(api.status(), Some(409));
    assert_eq!(api.message(), message);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
}
