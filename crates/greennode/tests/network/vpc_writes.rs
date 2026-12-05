#[path = "vpc_writes/delete_fixture.rs"]
mod delete_fixture;
use delete_fixture::{assert_locked_trace, fixture, is_locked};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use super::*;

const FIXTURES: &str = "tests/fixtures/network";

#[derive(Deserialize)]
struct Case {
    command: String,
    args: Vec<String>,
    requests: Vec<Request>,
}

#[derive(Deserialize)]
struct Request {
    method: String,
    path: String,
    status: u16,
    response: Option<Value>,
    body: Option<Value>,
}

fn cases() -> Vec<Case> {
    serde_json::from_str(include_str!("../fixtures/network/vpc-writes.json")).unwrap()
}

fn run(
    server: &Server,
    command: &str,
    args: &[&str],
    format: &str,
    read_only: bool,
) -> (ExitCode, Vec<u8>, Vec<u8>) {
    let options = with_product_loopback(
        Product::Vserver,
        ConfigOptions::default().with_static_token(Secret::new(TOKEN)),
        server,
    );
    let locked = matches!(command, "delete-vpc" | "delete-route-table");
    let options = if locked {
        let options =
            greennode_sdk::testing::with_write_loopback(Product::Vserver, options, server);
        greennode_sdk::testing::with_write_loopback(Product::Dashboard, options, server)
    } else {
        options
    };
    invoke_in_mode(options, "proj-1", format, command, args, read_only)
}

#[test]
fn network_writes_match_go_commands_requests_and_goldens() {
    for case in cases() {
        for format in ["json", "table", "text"] {
            let server = fixture(
                case.requests
                    .iter()
                    .map(|request| {
                        let body = request
                            .response
                            .as_ref()
                            .map_or_else(String::new, Value::to_string);
                        response(&format!("{} Test", request.status), &body)
                    })
                    .collect(),
                is_locked(&case.command),
            );
            let args: Vec<_> = case.args.iter().map(String::as_str).collect();
            let (exit, stdout, stderr) = run(&server, &case.command, &args, format, false);
            assert_eq!(
                exit,
                ExitCode::SUCCESS,
                "{} ({format}) {}",
                case.command,
                String::from_utf8_lossy(&stderr)
            );
            assert!(stderr.is_empty());
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(FIXTURES)
                .join(format!("{}.{format}.golden", case.command));
            assert!(
                stdout == std::fs::read(path).unwrap(),
                "{} ({format}) output differs",
                case.command
            );
            let indices = if is_locked(&case.command) {
                assert_locked_trace(&server, &case.requests)
            } else {
                assert_eq!(server.requests(), case.requests.len(), "{}", case.command);
                (0..case.requests.len()).collect()
            };
            let heads = server.heads();
            let bodies = server.bodies();
            for (index, request) in indices.into_iter().zip(&case.requests) {
                let (head, body) = (&heads[index], &bodies[index]);
                let want = format!("{} /v2/proj-1/{} ", request.method, request.path);
                assert!(
                    head.starts_with(want.as_bytes()),
                    "{} used the wrong route",
                    case.command
                );
                match &request.body {
                    Some(want) => assert!(
                        serde_json::from_slice::<Value>(body)
                            .as_ref()
                            .is_ok_and(|value| value == want),
                        "{} sent the wrong body",
                        case.command
                    ),
                    None => assert!(body.is_empty(), "{} sent an unexpected body", case.command),
                }
            }
        }
    }
}

#[test]
fn every_network_write_refuses_read_only_mode_before_requests() {
    let server = Server::start(Vec::new());
    for case in cases() {
        let args: Vec<_> = case.args.iter().map(String::as_str).collect();
        let (exit, stdout, stderr) = run(&server, &case.command, &args, "json", true);
        assert_ne!(exit, ExitCode::SUCCESS, "{}", case.command);
        assert!(stdout.is_empty());
        assert!(String::from_utf8_lossy(&stderr).contains("ReadOnly"));
    }
    assert_eq!(server.requests(), 0);
}

#[test]
fn network_guarded_commands_require_yes_before_requests() {
    let server = Server::start(Vec::new());
    for case in cases()
        .into_iter()
        .filter(|case| case.args.iter().any(|arg| arg == "--yes"))
    {
        let args: Vec<_> = case
            .args
            .iter()
            .map(String::as_str)
            .filter(|arg| *arg != "--yes")
            .collect();
        let (exit, stdout, stderr) = run(&server, &case.command, &args, "json", false);
        assert_eq!(exit, ExitCode::from(2), "{}", case.command);
        assert!(stdout.is_empty());
        assert!(String::from_utf8_lossy(&stderr).contains("pass --yes to confirm"));
    }
    assert_eq!(server.requests(), 0);
}

#[test]
fn remove_acl_rule_distinguishes_missing_priority_from_priority_zero() {
    let server = Server::start(Vec::new());
    let (exit, stdout, stderr) = run(
        &server,
        "remove-network-acl-rule",
        &[
            "--network-acl-id",
            "acl-1",
            "--direction",
            "inbound",
            "--yes",
        ],
        "json",
        false,
    );
    assert_eq!(exit, ExitCode::from(2));
    assert!(stdout.is_empty());
    assert!(String::from_utf8_lossy(&stderr).contains("--priority is required"));
    assert_eq!(server.requests(), 0);
}

#[test]
fn create_dhcp_options_distinguishes_empty_dns_servers_from_missing() {
    let server = Server::start(Vec::new());
    for (json, expected) in [
        (r#"{}"#, "--dns-servers is required"),
        (r#"{"DNSServers":null}"#, "--dns-servers is required"),
        (
            r#"{"DNSServers":[]}"#,
            "vngcloud: invalid input: network.CreateDHCPOptions requires at least one DNS server",
        ),
    ] {
        let (exit, stdout, stderr) = run(
            &server,
            "create-dhcp-options",
            &["--name", "test", "--cli-input-json", json],
            "json",
            false,
        );
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
        assert_eq!(error["error"]["message"], expected);
    }
    assert_eq!(server.requests(), 0);
}

#[test]
fn route_acl_and_subnet_guard_diagnostics_omit_operands() {
    for (command, overrides, body, code, exit, expected, canaries) in [
        (
            "add-route",
            &[("--destination-cidr", "10.2.2.0/24")][..],
            "unchanged",
            "InvalidUsage",
            2,
            "route table already has a matching route with a different target; remove it first",
            &["rt-2", "10.2.2.0/24", "10.2.3.4", "10.2.3.5"][..],
        ),
        (
            "remove-route",
            &[("--destination-cidr", "192.0.2.0/24")],
            "unchanged",
            "NotFound",
            4,
            "route table has no route matching DestinationCIDR",
            &["rt-2", "192.0.2.0/24"],
        ),
        (
            "remove-route",
            &[],
            "duplicate-route",
            "InvalidUsage",
            2,
            "route table has 2 routes matching DestinationCIDR",
            &["rt-2", "10.2.2.0/24"],
        ),
        (
            "add-network-acl-rule",
            &[("--priority", "100")],
            "unchanged",
            "InvalidUsage",
            2,
            "requires Priority and Direction a pair without a conflicting rule; remove the existing rule first",
            &["acl-1", "100", "inbound"],
        ),
        (
            "remove-network-acl-rule",
            &[("--priority", "1299")],
            "unchanged",
            "NotFound",
            4,
            "network ACL has no rule matching Direction and Priority",
            &["acl-1", "1299", "inbound"],
        ),
        (
            "remove-network-acl-rule",
            &[("--priority", "2000")],
            "unchanged",
            "DefaultResource",
            1,
            "the matching network ACL rule is a default rule and cannot be removed",
            &["acl-1", "2000", "inbound"],
        ),
        (
            "update-subnet",
            &[],
            "secondary-subnet",
            "InvalidUsage",
            2,
            "subnet has 1 secondary subnet(s); rename is refused",
            &["subnet-1"],
        ),
        (
            "delete-subnet",
            &[],
            "foreign-vpc",
            "InvalidUsage",
            2,
            "requires VPCID the VPC containing the subnet",
            &["subnet-1", "vpc-1", "toy-other-vpc"],
        ),
        (
            "delete-subnet",
            &[],
            "deleted",
            "NotFound",
            4,
            "subnet is already DELETED",
            &["subnet-1"],
        ),
    ] {
        let case = cases()
            .into_iter()
            .find(|case| case.command == command)
            .unwrap();
        let mut args: Vec<_> = case.args.iter().map(String::as_str).collect();
        for &(flag, value) in overrides {
            let index = args.iter().position(|arg| *arg == flag).unwrap();
            args[index + 1] = value;
        }
        let mut response_body = case.requests[0].response.clone().unwrap();
        match body {
            "duplicate-route" => {
                let routes = response_body["data"]["routes"].as_array_mut().unwrap();
                let mut duplicate = routes[0].clone();
                duplicate["uuid"] = serde_json::json!("toy-second-route");
                routes.push(duplicate);
            }
            "secondary-subnet" => {
                response_body["secondarySubnets"] =
                    serde_json::json!([{"uuid":"toy-secondary-subnet"}])
            }
            "foreign-vpc" => response_body["networkUuid"] = serde_json::json!("toy-other-vpc"),
            "deleted" => response_body["status"] = serde_json::json!("DELETED"),
            _ => (),
        }
        let server = Server::start(vec![response("200 OK", &response_body.to_string())]);
        let (status, stdout, stderr) = run(&server, command, &args, "json", false);
        assert_eq!(status, ExitCode::from(exit), "{command}: {body}");
        assert!(stdout.is_empty());
        let stderr = String::from_utf8(stderr).unwrap();
        let error: Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(error["error"]["code"], code);
        assert!(
            canaries.iter().all(|value| !stderr.contains(value)),
            "{command}: {body}"
        );
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{command}: {body}"
        );
        assert_eq!(server.requests(), 1);
    }
}

#[test]
fn network_guard_rechecks_omit_resource_ids() {
    for (command, resource, id, field) in [
        ("add-route", "route table", "rt-2", "routes"),
        (
            "add-network-acl-rule",
            "network ACL",
            "acl-1",
            "aclPolicyRules",
        ),
    ] {
        let case = cases()
            .into_iter()
            .find(|case| case.command == command)
            .unwrap();
        let args: Vec<_> = case.args.iter().map(String::as_str).collect();
        let current = case.requests[0].response.as_ref().unwrap();
        let mut updated = current.clone();
        updated["data"][field] = serde_json::json!([]);
        let server = Server::start(vec![
            response("200 OK", &current.to_string()),
            response("200 OK", &updated.to_string()),
        ]);
        let (status, stdout, stderr) = run(&server, command, &args, "json", false);
        assert_eq!(status, ExitCode::from(1));
        assert!(stdout.is_empty());
        let stderr = String::from_utf8(stderr).unwrap();
        let error: Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(error["error"]["code"], "ResourceBusy");
        assert!(!stderr.contains(id));
        assert!(stderr.contains(&format!("{resource} changed since it was read")));
        assert_eq!(server.requests(), 2);
    }
}

#[test]
fn network_inactive_guards_omit_resource_ids() {
    for (command, resource, id) in [
        ("add-route", "route table", "rt-2"),
        ("add-network-acl-rule", "network ACL", "acl-1"),
    ] {
        let case = cases()
            .into_iter()
            .find(|case| case.command == command)
            .unwrap();
        let args: Vec<_> = case.args.iter().map(String::as_str).collect();
        let mut pending = case.requests[0].response.clone().unwrap();
        pending["data"]["status"] = serde_json::json!("PENDING");
        let server = Server::start(
            (0..30)
                .map(|_| response("200 OK", &pending.to_string()))
                .collect(),
        );
        let options = with_product_loopback(
            Product::Vserver,
            greennode_sdk::testing::with_clock(
                ConfigOptions::default().with_static_token(Secret::new(TOKEN)),
                greennode_sdk::testing::retry_clock(),
            ),
            &server,
        );
        let (status, stdout, stderr) =
            invoke_in_mode(options, "proj-1", "json", command, &args, false);
        assert_eq!(status, ExitCode::from(1));
        assert!(stdout.is_empty());
        let stderr = String::from_utf8(stderr).unwrap();
        let error: Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(error["error"]["code"], "ResourceBusy");
        assert!(!stderr.contains(id));
        assert!(stderr.contains(&format!("{resource} is not ACTIVE")));
        let requests = server.heads();
        assert!(!requests.is_empty());
        assert!(requests.iter().all(|head| head.starts_with(b"GET ")));
    }
}

#[test]
fn subnet_dependency_guards_omit_subnet_id() {
    let case = cases()
        .into_iter()
        .find(|case| case.command == "delete-subnet")
        .unwrap();
    let args: Vec<_> = case.args.iter().map(String::as_str).collect();
    for (index, body, expected) in [
        (
            1,
            serde_json::json!([{"uuid":"toy-server"}]),
            "server(s) attached",
        ),
        (
            2,
            serde_json::json!({"listData":[{"uuid":"toy-interface","subnetId":"subnet-1"}],"page":1,"pageSize":10000,"totalPage":1,"totalItem":1}),
            "network interface(s) attached",
        ),
        (
            3,
            serde_json::json!({"listData":[{"uuid":"toy-vip","subnetId":"subnet-1"}],"page":1,"pageSize":10000,"totalPage":1,"totalItem":1}),
            "virtual IP(s) attached",
        ),
    ] {
        let replies = case.requests[..index]
            .iter()
            .map(|req| response("200 OK", &req.response.as_ref().unwrap().to_string()))
            .chain([response("200 OK", &body.to_string())])
            .collect();
        let server = Server::start(replies);
        let (status, stdout, stderr) = run(&server, &case.command, &args, "json", false);
        assert_eq!(status, ExitCode::from(1));
        assert!(stdout.is_empty());
        let stderr = String::from_utf8(stderr).unwrap();
        let error: Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(error["error"]["code"], "ResourceInUse");
        assert!(!stderr.contains("subnet-1"));
        assert!(stderr.contains(expected));
        assert_eq!(server.requests(), index + 1);
    }
}

#[test]
fn network_resource_guard_refusals_omit_ids() {
    for (command, path, value, code, exit, phrase, canaries) in [
        (
            "delete-route-table",
            &["2"][..],
            serde_json::json!([{"uuid":"toy-subnet","routeTableUuid":"rt-2"}]),
            "ResourceInUse",
            1,
            "route table is named by a subnet",
            &["rt-2", "toy-subnet"][..],
        ),
        (
            "delete-route-table",
            &["1", "routeTableId"],
            serde_json::json!("rt-2"),
            "DefaultResource",
            1,
            "route table is the VPC's main route table",
            &["rt-2"],
        ),
        (
            "delete-network-acl",
            &["0", "data", "defaultAcl"],
            serde_json::json!(true),
            "DefaultResource",
            1,
            "network ACL is a default ACL",
            &["acl-1"],
        ),
        (
            "delete-network-acl",
            &["0", "data", "subnetAssociationList"],
            serde_json::json!(["toy-subnet"]),
            "ResourceInUse",
            1,
            "network ACL has 1 associated subnet(s)",
            &["acl-1", "toy-subnet"],
        ),
        (
            "associate-network-acl-subnet",
            &["1", "networkUuid"],
            serde_json::json!("toy-vpc"),
            "NotFound",
            4,
            "subnet does not belong to the ACL's VPC",
            &["subnet-3", "vpc-1", "toy-vpc"],
        ),
    ] {
        let case = cases()
            .into_iter()
            .find(|case| case.command == command)
            .unwrap();
        let args: Vec<_> = case.args.iter().map(String::as_str).collect();
        let reads = match command {
            "delete-route-table" => 3,
            "associate-network-acl-subnet" => 2,
            _ => 1,
        };
        let mut bodies: Vec<_> = case.requests[..reads]
            .iter()
            .map(|req| req.response.clone().unwrap())
            .collect();
        let mut body = &mut bodies[path[0].parse::<usize>().unwrap()];
        for &key in &path[1..] {
            body = &mut body[key];
        }
        *body = value;
        if path == ["1", "routeTableId"] {
            bodies[2] = serde_json::json!([{"uuid":"toy-subnet"}]);
        }
        let server = fixture(
            bodies
                .iter()
                .map(|body| response("200 OK", &body.to_string()))
                .collect(),
            is_locked(command),
        );
        let (status, stdout, stderr) = run(&server, command, &args, "json", false);
        assert_eq!(status, ExitCode::from(exit), "{command}");
        assert!(stdout.is_empty());
        let stderr = String::from_utf8(stderr).unwrap();
        let error: Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(error["error"]["code"], code);
        assert!(
            canaries.iter().all(|value| !stderr.contains(value)),
            "{command}"
        );
        assert!(stderr.contains(phrase));
        if is_locked(command) {
            assert_locked_trace(&server, &case.requests[..reads]);
        } else {
            assert_eq!(server.requests(), reads);
        }
    }
}

#[test]
fn absent_acl_after_detail_failure_omits_the_acl_id() {
    let server = Server::start(vec![
        response("500 Internal Server Error", "{}"),
        response(
            "200 OK",
            r#"{"listData":[],"page":1,"pageSize":1,"totalPage":0,"totalItem":0}"#,
        ),
    ]);
    let (exit, stdout, stderr) = run(
        &server,
        "delete-network-acl",
        &["--network-acl-id", "toy-absent-acl", "--yes"],
        "json",
        false,
    );
    assert_eq!(exit, ExitCode::from(4));
    assert!(stdout.is_empty());
    let stderr = String::from_utf8(stderr).unwrap();
    assert!(!stderr.contains("toy-absent-acl"));
    let error: Value = serde_json::from_str(&stderr).unwrap();
    assert_eq!(error["error"]["code"], "NotFound");
    assert_eq!(
        error["error"]["message"],
        "vngcloud: resource not found: network.GetNetworkACL: network ACL"
    );
    assert_eq!(server.requests(), 2);
    assert!(server.heads().iter().all(|head| head.starts_with(b"GET ")));
}

#[test]
fn vpc_and_dhcp_guards_omit_local_and_provider_operands() {
    for (command, index, field, value, code, phrase) in [
        (
            "delete-vpc",
            0,
            "serverCount",
            serde_json::json!(1),
            "ResourceInUse",
            "VPC has 1 server(s)",
        ),
        (
            "delete-vpc",
            1,
            "",
            serde_json::json!([{"uuid":"toy-child-subnet"}]),
            "ResourceInUse",
            "VPC has 1 subnet(s)",
        ),
        (
            "enable-vpc-private-dns",
            0,
            "dnsStatus",
            serde_json::json!("toy-status"),
            "UnexpectedStatus",
            "VPC has an unexpected dnsStatus",
        ),
        (
            "delete-dhcp-options",
            0,
            "uuid",
            serde_json::json!("toy-other-dhcp"),
            "RequestFailed",
            "returned a different DHCP options set",
        ),
        (
            "delete-dhcp-options",
            0,
            "associatedNetworks",
            serde_json::json!(["toy-attached-vpc"]),
            "ResourceInUse",
            "DHCP options set is attached to a VPC",
        ),
        (
            "set-vpc-dhcp-options",
            0,
            "dnsStatus",
            serde_json::json!("ENABLED"),
            "DefaultResource",
            "VPC has Private DNS enabled or a system DHCP options set",
        ),
        (
            "set-vpc-dhcp-options",
            1,
            "name",
            serde_json::json!("dhcp-option-dns-toy-name"),
            "DefaultResource",
            "DHCP options set is a system set",
        ),
        (
            "set-vpc-dhcp-options",
            1,
            "status",
            serde_json::json!("toy-status"),
            "ResourceBusy",
            "DHCP options set is not ACTIVE",
        ),
    ] {
        let case = cases()
            .into_iter()
            .find(|case| case.command == command)
            .unwrap();
        let args: Vec<_> = case.args.iter().map(String::as_str).collect();
        let mut bodies: Vec<_> = case.requests[..=index]
            .iter()
            .map(|req| req.response.clone().unwrap())
            .collect();
        if field.is_empty() {
            bodies[index] = value;
        } else {
            bodies[index][field] = value;
        }
        let server = fixture(
            bodies
                .iter()
                .map(|body| response("200 OK", &body.to_string()))
                .collect(),
            is_locked(command),
        );
        let (status, stdout, stderr) = run(&server, command, &args, "json", false);
        assert_eq!(status, ExitCode::from(1));
        assert!(stdout.is_empty());
        let stderr = String::from_utf8(stderr).unwrap();
        for canary in ["vpc-1", "dop-1", "toy-"] {
            assert!(!stderr.contains(canary), "{command} {field}");
        }
        let error: Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(error["error"]["code"], code);
        assert!(stderr.contains(phrase));
        if is_locked(command) {
            assert_locked_trace(&server, &case.requests[..=index]);
        } else {
            assert_eq!(server.requests(), index + 1);
        }
        assert!(server.heads().iter().all(|head| head.starts_with(b"GET ")));
    }
}
