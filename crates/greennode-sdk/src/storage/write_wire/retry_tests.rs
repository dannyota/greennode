use std::{future::Future, pin::Pin, time::Duration};

use super::*;
use crate::storage::key_writes::{ATTACH_KEY, DELETE_KEY, ENSURE_PRINCIPAL};
use crate::wire::product::sender::{Runtime, Sleeper};
use crate::{Config, ConfigOptions, EndpointOverrides, Secret};

struct Immediate;

impl Sleeper for Immediate {
    fn sleep(&self, _: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(std::future::ready(()))
    }
}

#[tokio::test]
async fn failed_dial_retries_only_repeatable_storage_writes() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    drop(listener);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-storage-token"))
        .with_endpoint_overrides(EndpointOverrides {
            storage: Some(origin),
            ..Default::default()
        });
    let client = Client::new(&Config::new(options).unwrap());
    let session = &client.session;
    let endpoint = session.endpoints().storage.as_ref().unwrap();
    let (ctx, _) = RequestContext::new();
    for (change, path, expected) in [
        (DELETE_KEY, &["key-1"][..], 4),
        (ENSURE_PRINCIPAL, &[][..], 4),
        (ATTACH_KEY, &["key-1"][..], 1),
    ] {
        let mut attempts = 0;
        let mut count_attempt = || {
            attempts += 1;
            0
        };
        let runtime = Runtime {
            sleeper: &Immediate,
            ..session.runtime(&ctx, &mut count_attempt).unwrap()
        };
        let result = execute_raw(
            runtime,
            endpoint,
            &change.operation(),
            &Options::with_sources(&crate::wire::product::guard::SourceSet::default()),
            path,
            &[],
            RouteAuth::Bearer(session.bearer_source()),
            Bytes::new(),
            &mut Evidence::new(),
        )
        .await;
        let Err(failure) = result else {
            panic!("a closed loopback listener accepted the request");
        };
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert!(failure.error().api_error().is_some_and(ApiError::retryable));
        assert_eq!(attempts, expected, "{}", change.op);
    }
}

#[test]
fn unsettled_preserves_the_full_project_order_recovery() {
    let evidence = Evidence::new();
    let cause =
        crate::storage::wire::error("storage.ListProjects", "", &"é".repeat(256), &evidence);
    let advice = "Run ListProjects and reconcile before any retry. Do not submit another project order until the outcome is known.";
    let failure = unsettled("storage.CreateProject", *cause, Some(()), advice, &evidence);
    let message = failure
        .error()
        .detail::<RecoveryAdvice>()
        .unwrap()
        .message();
    assert!(message.ends_with(advice));
    assert!(message.len() <= 512);
}
