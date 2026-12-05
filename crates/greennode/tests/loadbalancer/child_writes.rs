use super::*;

const LB: &str = "/v2/proj-1/loadBalancers/lb-1";
const LB_READY: &str = r#"{"data":{"uuid":"lb-1","progressStatus":"CREATED"}}"#;
const POOL_READY: &str = r#"{"data":{"uuid":"pool-1","progressStatus":"CREATED"}}"#;
const PROJECT: &[&str] = &["--project-id", "proj-1"];
const DELETE_POOL: &[&str] = &[
    "delete-pool",
    "--load-balancer-id",
    "lb-1",
    "--pool-id",
    "pool-1",
];
const DELETE_LISTENER: &[&str] = &[
    "delete-listener",
    "--load-balancer-id",
    "lb-1",
    "--listener-id",
    "listener-1",
];
const DELETE_POLICY: &[&str] = &[
    "delete-policy",
    "--load-balancer-id",
    "lb-1",
    "--listener-id",
    "listener-1",
    "--policy-id",
    "policy-1",
];

#[tokio::test]
async fn child_deletes_require_yes_and_respect_read_only() {
    let server = Server::start(vec![]);
    for command in [DELETE_POOL, DELETE_LISTENER, DELETE_POLICY] {
        let args = [command, PROJECT].concat();
        let (exit, stdout, stderr) = invoke(&server, &args, false).await;
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert!(String::from_utf8_lossy(&stderr).contains("--yes"));
        let args = [args.as_slice(), &["--yes", "--read-only"]].concat();
        let (exit, stdout, stderr) = invoke(&server, &args, false).await;
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert!(String::from_utf8_lossy(&stderr).contains("ReadOnly"));
    }
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn child_deletes_match_go_goldens_after_confirming_absence() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for (command, path, child) in [
        (DELETE_POOL, "pools/pool-1", POOL_READY),
        (
            DELETE_LISTENER,
            "listeners/listener-1",
            r#"{"data":{"uuid":"listener-1","progressStatus":"CREATED"}}"#,
        ),
        (
            DELETE_POLICY,
            "listeners/listener-1/l7policies/policy-1",
            r#"{"data":{"uuid":"policy-1","progressStatus":"CREATED"}}"#,
        ),
    ] {
        for format in ["json", "table", "text"] {
            let mut plan = Vec::new();
            let route = format!("{LB}/{path}");
            plan.extend([
                ("GET", LB.to_owned(), "200 OK", LB_READY),
                ("GET", route.clone(), "200 OK", child),
            ]);
            if command == DELETE_POOL {
                plan.push(("GET", format!("{LB}/listeners"), "200 OK", r#"{"data":[]}"#));
            }
            plan.push(("DELETE", route.clone(), "202 Accepted", ""));
            if command == DELETE_POLICY {
                plan.push(("GET", route, "404 Not Found", "{}"));
            } else {
                let collection = if command == DELETE_POOL {
                    "pools"
                } else {
                    "listeners"
                };
                plan.push((
                    "GET",
                    format!("{LB}/{collection}"),
                    "200 OK",
                    r#"{"data":[]}"#,
                ));
            }
            plan.push(("GET", LB.to_owned(), "200 OK", LB_READY));
            let replies = plan
                .iter()
                .map(|(_, _, status, body)| response(status, body))
                .collect();
            let server = if command == DELETE_POLICY {
                Server::start(replies)
            } else {
                locked_delete_server(replies)
            };
            let args = [command, PROJECT, &["--yes", "--output", format]].concat();
            let (exit, stdout, stderr) = invoke(&server, &args, false).await;
            assert_eq!(exit, ExitCode::SUCCESS, "{}/{format}", command[0]);
            assert!(stderr.is_empty());
            let golden = root.join(format!(
                "tests/fixtures/loadbalancer/{}.{format}.golden",
                command[0]
            ));
            assert_eq!(stdout, std::fs::read(golden).unwrap(), "{}", command[0]);
            if command == DELETE_POLICY {
                assert_eq!(server.requests(), plan.len());
                for (head, (method, route, _, _)) in server.heads().iter().zip(&plan) {
                    assert!(head.starts_with(format!("{method} {route} ").as_bytes()));
                }
            } else {
                let paths: Vec<_> = plan
                    .iter()
                    .map(|(method, route, _, _)| (*method, route.clone()))
                    .collect();
                assert_locked_plan(&server, &paths);
            }
        }
    }
}

#[tokio::test]
async fn child_pool_delete_refuses_a_listeners_default_pool() {
    let server = locked_delete_server(vec![
        response("200 OK", LB_READY),
        response("200 OK", POOL_READY),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"listener_1","defaultPoolId":"pool-1"}]}"#,
        ),
    ]);
    let args = [DELETE_POOL, PROJECT, &["--yes"]].concat();
    let (exit, stdout, stderr) = invoke(&server, &args, false).await;
    assert_eq!(exit, ExitCode::from(1));
    assert!(stdout.is_empty());
    let stderr_text = String::from_utf8_lossy(&stderr);
    assert!(!stderr_text.contains("pool-1") && !stderr_text.contains("listener_1"));
    let envelope: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(envelope["error"]["code"], "ResourceInUse");
    assert_eq!(
        envelope["error"]["message"],
        "loadbalancer: resource in use: loadbalancer.DeletePool: pool is used as a listener's default pool"
    );
    assert!(envelope["error"].get("status").is_none());
    assert!(envelope["error"].get("operation").is_none());
    assert_locked_plan(
        &server,
        &[
            ("GET", LB.to_owned()),
            ("GET", format!("{LB}/pools/pool-1")),
            ("GET", format!("{LB}/listeners")),
        ],
    );
}

#[tokio::test]
async fn child_delete_preserves_partial_when_confirmation_is_denied() {
    let server = locked_delete_server(vec![
        response("200 OK", LB_READY),
        response(
            "200 OK",
            r#"{"data":{"uuid":"listener-1","progressStatus":"CREATED"}}"#,
        ),
        response("202 Accepted", ""),
        response("403 Forbidden", r#"{"message":"lookup denied"}"#),
    ]);
    let args = [DELETE_LISTENER, PROJECT, &["--yes"]].concat();
    let (exit, stdout, stderr) = invoke(&server, &args, false).await;
    assert_eq!(exit, ExitCode::from(1));
    assert_eq!(
        stdout,
        include_bytes!("../fixtures/loadbalancer/delete-listener.partial.json.golden")
    );
    assert_eq!(
        stderr,
        include_bytes!("../fixtures/loadbalancer/delete-listener.partial.stderr.golden")
    );
    assert_locked_plan(
        &server,
        &[
            ("GET", LB.to_owned()),
            ("GET", format!("{LB}/listeners/listener-1")),
            ("DELETE", format!("{LB}/listeners/listener-1")),
            ("GET", format!("{LB}/listeners")),
        ],
    );
}

#[tokio::test]
async fn readiness_guards_omit_load_balancer_and_child_ids() {
    use greennode_sdk::testing::{ResponseBodyClock, with_clock};
    use std::{sync::Arc, time::Duration};

    for (args, initial, operation, resource, canary) in [
        (
            &[
                "update-pool",
                "--load-balancer-id",
                "lb-1",
                "--pool-id",
                "pool-1",
                "--algorithm",
                "ROUND_ROBIN",
            ][..],
            None,
            "UpdatePool",
            "load balancer or pool",
            "pool-1",
        ),
        (
            DELETE_LISTENER,
            None,
            "DeleteListener",
            "load balancer or listener",
            "listener-1",
        ),
        (
            &[
                "resize-load-balancer",
                "--load-balancer-id",
                "lb-1",
                "--package-id",
                "toy-new-package",
            ][..],
            Some(
                r#"{"data":{"uuid":"lb-1","packageId":"toy-current-package","progressStatus":"UPDATING"}}"#,
            ),
            "ResizeLoadBalancer",
            "load balancer",
            "toy-new-package",
        ),
    ] {
        let (arrived, started) = tokio::sync::oneshot::channel();
        let replies = initial
            .into_iter()
            .map(|body| response("200 OK", body))
            .chain([Response::StallBeforeHead(arrived)])
            .collect();
        let locked = args == DELETE_LISTENER;
        let server = if locked {
            locked_delete_server(replies)
        } else {
            Server::start(replies)
        };
        let clock = Arc::new(ResponseBodyClock::new());
        let options = with_product_loopback(
            Product::Vlb,
            with_clock(
                ConfigOptions::default().with_static_token(Secret::new(BEARER)),
                clock.clone(),
            ),
            &server,
        );
        let options = if locked {
            let options = with_write_loopback(Product::Vlb, options, &server);
            let options = with_write_loopback(Product::Vserver, options, &server);
            with_write_loopback(Product::Dashboard, options, &server)
        } else {
            options
        };
        let args = [args, PROJECT, &["--yes"]].concat();
        let mut stdin = std::io::empty();
        let invocation = invoke_options(&args, false, options, &mut stdin);
        tokio::pin!(invocation);
        let (exit, stdout, stderr) = tokio::select! {
            result = &mut invocation => result,
            started = started => {
                started.unwrap();
                clock.advance(Duration::from_secs(600));
                invocation.await
            }
        };
        assert_eq!(exit, ExitCode::from(1));
        assert!(stdout.is_empty());
        let stderr = String::from_utf8(stderr).unwrap();
        assert!(!stderr.contains("lb-1") && !stderr.contains(canary));
        let error: serde_json::Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(error["error"]["code"], "ResourceBusy");
        assert_eq!(
            error["error"]["message"],
            format!(
                "loadbalancer: resource busy: loadbalancer.{operation}: {resource} is not ready within 10m0s; nothing sent"
            )
        );
        if locked {
            assert_locked_plan(&server, &[("GET", LB.to_owned())]);
        } else {
            assert_eq!(server.requests(), 1 + usize::from(initial.is_some()));
        }
        assert!(server.heads().iter().all(|head| head.starts_with(b"GET ")));
    }
}
