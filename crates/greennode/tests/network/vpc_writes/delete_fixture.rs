use super::*;

pub(super) fn is_locked(command: &str) -> bool {
    matches!(command, "delete-vpc" | "delete-route-table")
}

pub(super) fn fixture(responses: Vec<Response>, locked: bool) -> Server {
    if locked {
        Server::start_with_probes(
            responses,
            "/accounts-api/v1/auth/userinfo",
            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
            Some((
                "/v1/projects",
                r#"{"projects":[{"projectId":"proj-1","region":"hcm-3"}]}"#,
            )),
        )
    } else {
        Server::start(responses)
    }
}

pub(super) fn assert_locked_trace(server: &Server, requests: &[Request]) -> Vec<usize> {
    let mut expected = vec![
        "GET /accounts-api/v1/auth/userinfo ".to_owned(),
        "GET /v1/projects ".to_owned(),
        "GET /accounts-api/v1/auth/userinfo ".to_owned(),
        "GET /v1/projects ".to_owned(),
    ];
    let mut indices = Vec::new();
    for request in requests {
        if request.method == "DELETE" {
            expected.extend([
                "GET /accounts-api/v1/auth/userinfo ".into(),
                "GET /v1/projects ".into(),
            ]);
        }
        indices.push(expected.len());
        expected.push(format!("{} /v2/proj-1/{} ", request.method, request.path));
    }
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, expected) in heads.iter().zip(&expected) {
        assert!(head.starts_with(expected.as_bytes()));
    }
    indices
}
