use super::*;

const GROUP: &str =
    include_str!("../../../greennode-sdk/tests/fixtures/compute/server-floating-group.json");
const SAFE: &str =
    include_str!("../../../greennode-sdk/tests/fixtures/compute/server-floating-rules.json");
const QUOTE: &str =
    include_str!("../../../greennode-sdk/tests/fixtures/compute/server-order-quote.json");
const INVENTORY: &str =
    include_str!("../../../greennode-sdk/tests/fixtures/compute/server-order-inventory.json");
const ACK: &str =
    include_str!("../../../greennode-sdk/tests/fixtures/compute/server-order-accepted.json");
const ACTIVE: &str =
    include_str!("../../../greennode-sdk/tests/fixtures/compute/server-floating-active.json");

const CREATE: &[&str] = &[
    "create-server",
    "--project-id",
    "proj-1",
    "--name",
    "web-1",
    "--zone-id",
    "zone-1",
    "--flavor-id",
    "flavor-1",
    "--image-id",
    "image-1",
    "--vpc-id",
    "vpc-1",
    "--subnet-id",
    "subnet-1",
    "--security-group-id",
    "sg-1",
    "--ssh-key-id",
    "key-1",
    "--root-disk-size",
    "20",
    "--root-disk-type-id",
    "disk-1",
    "--max-price",
    "20",
    "--attach-floating-ip",
];

fn floating_server() -> Server {
    Server::start(vec![
        response("200 OK", INVENTORY),
        response("200 OK", GROUP),
        response("200 OK", SAFE),
        response("200 OK", QUOTE),
        response("200 OK", GROUP),
        response("200 OK", SAFE),
        response("202 Accepted", ACK),
        response("200 OK", ACTIVE),
    ])
}

#[tokio::test]
async fn floating_create_matches_the_go_goldens() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for format in ["json", "table", "text"] {
        let server = floating_server();
        let args = [CREATE, &["--output", format]].concat();
        let (exit, stdout, stderr) = invoke(&server, &args, false).await;
        assert_eq!(exit, ExitCode::SUCCESS);
        assert!(stderr.is_empty());
        let golden = root.join(format!(
            "tests/fixtures/compute/create-server-floating-ip.{format}.golden"
        ));
        assert_eq!(stdout, std::fs::read(golden).unwrap(), "{format}");
        assert_floating_routes(&server);
    }
    let server = floating_server();
    let args = [CREATE, &["--output", "text", "--query", "Server.PublicIP"]].concat();
    let (exit, stdout, stderr) = invoke(&server, &args, false).await;
    assert_eq!(exit, ExitCode::SUCCESS);
    assert!(stderr.is_empty());
    assert_eq!(
        stdout,
        include_bytes!(
            "../fixtures/render/golden/compute-create-server-floating-ip-query.text.golden"
        )
    );
    assert_floating_routes(&server);
}

fn assert_floating_routes(server: &Server) {
    let routes = [
        "GET /v2/proj-1/servers?page=1&size=10000 ",
        "GET /v2/proj-1/secgroups/sg-1 ",
        "GET /v2/proj-1/secgroups/sg-1/secGroupRules ",
        "POST /portal/v1/price ",
        "GET /v2/proj-1/secgroups/sg-1 ",
        "GET /v2/proj-1/secgroups/sg-1/secGroupRules ",
        "POST /v2/proj-1/servers ",
        "GET /v2/proj-1/servers/server-1 ",
    ];
    let heads = server.heads();
    assert_eq!(heads.len(), routes.len());
    assert!(
        heads
            .iter()
            .zip(routes)
            .all(|(head, route)| head.starts_with(route.as_bytes()))
    );
}

#[tokio::test]
async fn create_inventory_errors_are_usage_and_list_ignores_extra_alias() {
    for args in [CREATE, &CREATE[..CREATE.len() - 1]] {
        for inventory in [
            r#"{"listData":[],"page":1,"pageSize":"bad","totalPage":1,"totalItem":0}"#,
            r#"{"listData":{},"page":1,"pageSize":10000,"totalPage":1,"totalItem":0}"#,
            r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":1,"totalItem":0,"totalItems":1}"#,
            r#"{"listData":[],"items":[],"page":1,"pageSize":10000,"totalPage":1,"totalItem":0}"#,
        ] {
            let server = Server::start(vec![response("200 OK", inventory)]);
            let (exit, stdout, _) = invoke(&server, args, false).await;
            assert_eq!(exit, ExitCode::from(2));
            assert!(stdout.is_empty());
        }
    }
    for inventory in [
        r#"{"listData":[],"items":[],"page":1,"pageSize":10000,"totalPage":1,"totalItem":0}"#,
        r#"{"listData":[],"page":1,"pageSize":10000,"totalPage":1,"totalItem":0,"totalItems":1}"#,
    ] {
        let server = Server::start(vec![response("200 OK", inventory)]);
        let (exit, _, _) =
            invoke(&server, &["list-servers", "--project-id", "proj-1"], false).await;
        assert_eq!(exit, ExitCode::SUCCESS);
    }
    let agreeing_aliases = r#"{"listData":[],"page":1,"pageSize":10000,"size":10000,"totalPage":1,"totalPages":1,"totalItem":0,"totalItems":0,"total":0}"#;
    let server = Server::start(vec![
        response("200 OK", agreeing_aliases),
        response("200 OK", QUOTE),
        response("202 Accepted", ACK),
    ]);
    let args = [&CREATE[..CREATE.len() - 1], &["--no-wait"]].concat();
    let (exit, _, _) = invoke(&server, &args, false).await;
    assert_eq!(exit, ExitCode::SUCCESS);
}

#[tokio::test]
async fn create_inventory_envelope_shape_errors_are_usage_in_both_modes() {
    let reflected = format!("[\"{BEARER}\"]");
    let usage = serde_json::json!({"error": {
        "code": "InvalidUsage",
        "message": "vngcloud: invalid input: compute.CreateServer: incomplete server inventory"
    }});
    let invalid = serde_json::json!({"error": {
        "code": "InvalidResponse",
        "message": "response failed validation; body withheld",
        "operation": "compute.ListServers"
    }});
    let page_walk = serde_json::json!({"error": {
        "code": "InvalidUsage",
        "message": "vngcloud: invalid input: compute.CreateServer: could not confirm no server has the requested name: incomplete inventory"
    }});
    let cases = [
        ("array", "[]", 2, usage.clone()),
        ("string", r#""inventory""#, 2, usage.clone()),
        ("number", "42", 2, usage.clone()),
        ("null", "null", 2, usage.clone()),
        (
            "empty body",
            "",
            1,
            serde_json::json!({"error": {
                "code": "InvalidResponse",
                "message": "invalid server response; body withheld",
                "status": 200,
                "operation": "compute.ListServers"
            }}),
        ),
        (
            "whitespace-only body",
            " \t\r\n",
            1,
            serde_json::json!({"error": {
                "code": "RequestFailed",
                "message": "response failed to decode; body withheld",
                "operation": "compute.ListServers"
            }}),
        ),
        ("truncated JSON", r#"{"listData":["#, 1, invalid.clone()),
        (
            "missing listData",
            r#"{"page":1,"pageSize":10000,"totalPage":1,"totalItem":0}"#,
            2,
            usage.clone(),
        ),
        (
            "wrong listData type",
            r#"{"listData":{},"page":1,"pageSize":10000,"totalPage":1,"totalItem":0}"#,
            2,
            usage.clone(),
        ),
        (
            "zero page size",
            r#"{"listData":[],"page":1,"pageSize":0,"totalPage":1,"totalItem":0}"#,
            2,
            usage,
        ),
        (
            "wrong page",
            r#"{"listData":[],"page":2,"pageSize":10000,"totalPage":1,"totalItem":0}"#,
            2,
            page_walk.clone(),
        ),
        (
            "page exceeds page size",
            r#"{"listData":[{"uuid":"server-a","name":"other-a"},{"uuid":"server-b","name":"other-b"}],"page":1,"pageSize":1,"totalPage":1,"totalItem":2}"#,
            2,
            page_walk,
        ),
        ("reflected array", reflected.as_str(), 1, invalid.clone()),
        (
            "noncanonical listData",
            r#"{"ListData":[],"page":1,"pageSize":10000,"totalPage":1,"totalItem":0}"#,
            1,
            invalid,
        ),
    ];
    let mut failed = Vec::new();
    for (mode, args) in [
        ("floating", CREATE),
        ("ordinary", &CREATE[..CREATE.len() - 1]),
    ] {
        for (kind, inventory, code, diagnostic) in &cases {
            let server = Server::start(vec![response("200 OK", inventory)]);
            let (exit, stdout, stderr) = invoke(&server, args, false).await;
            let envelope_matches = serde_json::from_slice::<serde_json::Value>(&stderr)
                .is_ok_and(|actual| &actual == diagnostic);
            if exit != ExitCode::from(*code)
                || !envelope_matches
                || !stdout.is_empty()
                || server.requests() != 1
            {
                failed.push((mode, kind));
            }
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

#[tokio::test]
async fn floating_create_refuses_unrestricted_login_and_honors_read_only() {
    let unsafe_rules = SAFE.replace("192.0.2.8/32", "0.0.0.0/0");
    let server = Server::start(vec![
        response("200 OK", INVENTORY),
        response("200 OK", GROUP),
        response("200 OK", &unsafe_rules),
    ]);
    let (exit, stdout, _) = invoke(&server, &[CREATE, &["--read-only"]].concat(), false).await;
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert_eq!(server.requests(), 0);
    let (exit, stdout, stderr) = invoke(&server, CREATE, false).await;
    assert_eq!(exit, ExitCode::from(1));
    assert!(stdout.is_empty());
    let refusal: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(refusal["error"]["code"], "OpenLogin");
    assert!(refusal["error"].get("status").is_none());
    assert!(refusal["error"].get("operation").is_none());
    assert_eq!(server.requests(), 3);
}
