use super::*;

#[tokio::test]
async fn delete_rejects_unproven_database_preflight_404() {
    let server = locked_server(vec![response("404 Not Found", b"{}")]);
    let failure = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_database_requests(&server, false, false);
}

#[tokio::test]
async fn delete_rejects_unproven_database_preflight_404_when_truncated() {
    let server = locked_server(vec![crate::wire::test_server::Response::RawClose(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
    )]);
    let failure = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_database_requests(&server, false, false);
}

#[tokio::test]
async fn database_delete_404_is_unconfirmed() {
    let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
    replies.push(response("404 Not Found", b"{}"));
    let server = locked_server(replies);
    let failure = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_database_requests(&server, true, false);
}

#[tokio::test]
async fn delete_confirmation_stops_on_truncated_database_response() {
    let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
    replies.extend([
        response("204 No Content", b""),
        Response::RawClose(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
    ]);
    let server = locked_server(replies);
    let failure = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap_err();
    assert_database_requests(&server, true, true);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.error().receipt_refused());
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}

#[tokio::test]
async fn delete_reports_observed_database_preflight_absence() {
    let server = locked_server(vec![database_absent()]);
    let failure = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_database_requests(&server, false, false);
}

#[tokio::test]
async fn delete_confirms_observed_database_absence() {
    let body = br#"{"code":404,"message":"not_found","errors":[{"message":"Resource not found","fieldError":null,"typeError":null,"action":null,"request":null}]}"#;
    let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
    replies.extend([
        response("204 No Content", b""),
        Response::Http {
            status: "404 Not Found".into(),
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body: body.to_vec(),
        },
    ]);
    let server = locked_server(replies);
    let output = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap();
    assert!(output.deleted);
    assert_database_requests(&server, true, true);
}

pub(super) fn locked_server(responses: Vec<Response>) -> Server {
    Server::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        None,
    )
}

pub(super) fn fixture(server: &Server) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_static_token(Secret::new(BEARER));
    let options = with_write_loopback(Product::Database, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

pub(super) fn assert_database_requests(server: &Server, write: bool, confirmation: bool) {
    assert_database_polls(server, write, usize::from(confirmation));
}

pub(super) fn assert_database_polls(server: &Server, write: bool, polls: usize) {
    let mut expected = vec![
        ("GET", "/accounts-api/v1/auth/userinfo"),
        ("GET", "/vdb-relational/v1/database-instances/id/db-1"),
    ];
    if write {
        expected.extend([
            ("GET", "/vdb-relational/v1/database-instances"),
            ("GET", "/vdb-relational/v1/database-instances"),
            ("GET", "/vdb-relational/v1/database-instances/zones"),
            ("GET", "/vdb-relational/v1/backups/insId/db-1"),
            ("GET", "/accounts-api/v1/auth/userinfo"),
            ("POST", "/vdb-relational/v1/database-instances/db-1/delete"),
        ]);
    }
    expected.extend(std::iter::repeat_n(
        ("GET", "/vdb-relational/v1/database-instances/id/db-1"),
        polls,
    ));
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, (method, path)) in heads.iter().zip(expected) {
        let line = std::str::from_utf8(head).unwrap().lines().next().unwrap();
        let mut parts = line.split_whitespace();
        assert_eq!(parts.next(), Some(method));
        assert_eq!(parts.next().unwrap().split('?').next(), Some(path));
    }
}

pub(super) fn assert_preflight_requests(server: &Server, reads: usize) {
    assert_preflight_with_probe(server, reads, false);
}

pub(super) fn assert_preflight_with_probe(server: &Server, reads: usize, write_probe: bool) {
    let mut expected = vec![("GET", "/accounts-api/v1/auth/userinfo")];
    let routes = [
        ("GET", "/vdb-relational/v1/database-instances/id/db-1"),
        ("GET", "/vdb-relational/v1/database-instances"),
        ("GET", "/vdb-relational/v1/database-instances"),
        ("GET", "/vdb-relational/v1/database-instances/zones"),
        ("GET", "/vdb-relational/v1/backups/insId/db-1"),
    ];
    expected.extend_from_slice(&routes[..reads]);
    if write_probe {
        expected.push(("GET", "/accounts-api/v1/auth/userinfo"));
    }
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, (method, path)) in heads.iter().zip(expected) {
        let line = std::str::from_utf8(head).unwrap().lines().next().unwrap();
        let mut parts = line.split_whitespace();
        assert_eq!(parts.next(), Some(method));
        assert_eq!(parts.next().unwrap().split('?').next(), Some(path));
    }
}
