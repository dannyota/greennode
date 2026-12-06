use super::*;
use crate::wire::product::decision::{Exchange, Route};

struct Activation {
    caller_ready: tokio::sync::oneshot::Receiver<()>,
    caller_release: tokio::sync::oneshot::Sender<()>,
    guard_ready: tokio::sync::oneshot::Receiver<()>,
    guard_release: tokio::sync::oneshot::Sender<()>,
}

fn replies(target: Target) -> (Vec<Response>, Vec<String>) {
    let path = target_path(target);
    let mut replies = vec![
        reply("200 OK", CALLER),
        reply("200 OK", PROJECTS),
        reply("200 OK", CALLER),
        reply("200 OK", PROJECTS),
        target.target_reply(),
    ];
    let mut expected = vec![
        CALLER_PATH.into(),
        PROJECT_PATH.into(),
        CALLER_PATH.into(),
        PROJECT_PATH.into(),
        format!("GET {path}"),
    ];
    if matches!(target, Target::Table) {
        replies.push(reply("200 OK", r#"{"id":"vpc-1"}"#));
        expected.push("GET /v2/proj-1/networks/vpc-1".into());
    }
    replies.extend([
        reply("200 OK", "[]"), reply("200 OK", CALLER), reply("200 OK", PROJECTS),
        reply(if matches!(target, Target::Vpc) { "200 OK" } else { "202 Accepted" }, "accepted"),
        reply("404 Not Found", match target {
            Target::Vpc => r#"{"message":"The VPC vpc-1 was not found in the requested project inventory"}"#,
            Target::Table => r#"{"message":"The route table table-1 was not found in the requested project inventory"}"#,
        }),
    ]);
    expected.extend([
        "GET /v2/proj-1/networks/vpc-1/subnets".into(),
        CALLER_PATH.into(),
        PROJECT_PATH.into(),
        format!("DELETE {path}"),
        format!("GET {path}"),
    ]);
    (replies, expected)
}

async fn unlocked_caller_keeps_live_discovery(config: &Config) -> bool {
    exit::scope(async {
        let ctx = RequestContext::new().0;
        let mut evidence = Evidence::for_write();
        let sources = Default::default();
        let route = Route {
            operation: "project.ListProjects",
            method: Method::GET,
            template: "v1/projects",
            product: "vserver",
            probe_project: true,
            recovery: true,
        };
        let exchange = Exchange::new(config.session(), &ctx, route, None, &sources).unwrap();
        match exchange.verify(&mut evidence).await {
            Ok(_) => false,
            Err(error) => error
                .api_error()
                .is_some_and(|api| api.code() == "InvalidResponse"),
        }
    })
    .await
}

async fn caller_scope(target: Target, at_activation: bool) {
    let unrelated =
        serde_json::json!({"projects":[{"projectId":"v1","region":"hcm-3","name":LATE}]})
            .to_string();
    let (mut replies, mut expected) = replies(target);
    let (unauthorized, first_ready, first_release) = gated(reply("401 Unauthorized", "{}"));
    replies[2] = unauthorized;
    replies.insert(3, reply("200 OK", CALLER));
    expected.insert(3, CALLER_PATH.into());
    let activation = if at_activation {
        let (caller, caller_ready, caller_release) = gated(reply("200 OK", CALLER));
        replies.insert(3, caller);
        expected.insert(3, CALLER_PATH.into());
        let index = expected
            .iter()
            .position(|path| path == "GET /v2/proj-1/networks/vpc-1/subnets")
            .unwrap();
        let (guard, guard_ready, guard_release) = gated(replies.remove(index));
        replies.insert(index, guard);
        replies.insert(index + 1, reply("200 OK", &unrelated));
        expected.insert(index + 1, PROJECT_PATH.into());
        Some(Activation {
            caller_ready,
            caller_release,
            guard_ready,
            guard_release,
        })
    } else {
        replies.insert(3, reply("200 OK", CALLER));
        replies.insert(4, reply("200 OK", &unrelated));
        expected.insert(3, CALLER_PATH.into());
        expected.insert(4, PROJECT_PATH.into());
        None
    };
    let server = Server::start(replies);
    let provider = Arc::new(Refreshing {
        refreshed: AtomicBool::new(false),
    });
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(provider.clone());
    let options = with_write_loopback(Product::Vserver, options, &server);
    let options = with_write_loopback(Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    let client = crate::network::Client::new(&config);
    let mut deleting = Box::pin(delete_wait(target, &client));
    tokio::select! {
        _ = &mut deleting => panic!("delete finished before the controlled restart"),
        ready = first_ready => ready.unwrap(),
    }
    let concurrent = config.clone();
    let discovery = tokio::spawn(async move {
        exit::scope(async {
            let ctx = RequestContext::new().0;
            let mut evidence = Evidence::for_write();
            concurrent
                .session()
                .require_decision_project_id(&ctx, &mut evidence, &Default::default())
                .await
                .unwrap()
                .0
        })
        .await
    });
    if let Some(activation) = activation {
        activation.caller_ready.await.unwrap();
        first_release.send(()).unwrap();
        tokio::select! {
            _ = &mut deleting => panic!("delete finished before the controlled activation"),
            ready = activation.guard_ready => ready.unwrap(),
        }
        assert!(provider.refreshed.load(Ordering::SeqCst));
        activation.caller_release.send(()).unwrap();
        assert_eq!(discovery.await.unwrap(), "v1");
        activation.guard_release.send(()).unwrap();
    } else {
        assert_eq!(discovery.await.unwrap(), "v1");
        first_release.send(()).unwrap();
    }
    let result = deleting.await;
    assert!(provider.refreshed.load(Ordering::SeqCst));
    let before = server.requests();
    assert!(unlocked_caller_keeps_live_discovery(&config).await);
    assert_eq!(server.requests(), before);
    assert!(
        result.is_ok(),
        "unrelated discovery interrupted the locked delete"
    );
    assert_eq!(requests(&server), expected);
}

#[tokio::test]
async fn a_vpc_restart_ignores_an_unrelated_discovery_proof() {
    caller_scope(Target::Vpc, false).await;
}

#[tokio::test]
async fn a_table_restart_ignores_an_unrelated_discovery_proof() {
    caller_scope(Target::Table, false).await;
}

#[tokio::test]
async fn a_vpc_activation_ignores_an_unrelated_discovery_proof() {
    caller_scope(Target::Vpc, true).await;
}

#[tokio::test]
async fn a_table_activation_ignores_an_unrelated_discovery_proof() {
    caller_scope(Target::Table, true).await;
}
