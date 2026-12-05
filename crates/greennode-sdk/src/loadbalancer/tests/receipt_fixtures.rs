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
