use super::*;
use crate::wire::product::{decision, exit};

async fn run_ordinary(server: &Server, hook: Option<&(dyn Fn() + Sync)>) -> Result<(), Error> {
    let provider = Provider::default();
    let source = PublicSource(&provider);
    let clients = client(server);
    let (ctx, clock, deadline) = ctx();
    let sleeper = Immediate::default();
    let mut jitter = || 0;
    let op = operation(Method::GET, redirect::Retry::Once);
    super::super::run(
        Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &clock,
            deadline,
            sleeper: &sleeper,
            discovery: None,
            jitter: &mut jitter,
        },
        &op,
        Auth::Bearer(&source),
        &request(&format!("{}/v1/clusters/cluster-1", server.origin)),
        RouteInputs {
            before_handoff: hook,
            ..RouteInputs::default()
        },
    )
    .await
    .map(drop)
    .map_err(|failure| failure.error)
}

#[tokio::test]
async fn revocation_before_handoff_stops_an_ordinary_request() {
    exit::scope(async {
        let server = Server::start(vec![response("200 OK", &[])]);
        let hook = decision::revoke;
        let result = run_ordinary(&server, Some(&hook)).await;
        assert!(result.is_err());
        assert_eq!(server.requests(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_revoked_operation_sends_no_ordinary_request() {
    exit::scope(async {
        let server = Server::start(vec![response("200 OK", &[])]);
        decision::revoke();
        assert!(run_ordinary(&server, None).await.is_err());
        assert_eq!(server.requests(), 0);
    })
    .await;
}

#[tokio::test]
async fn an_unrevoked_operation_sends_an_ordinary_request() {
    exit::scope(async {
        let server = Server::start(vec![response("200 OK", &[])]);
        assert!(run_ordinary(&server, None).await.is_ok());
        assert_eq!(server.requests(), 1);
    })
    .await;
}
