use super::*;

pub(super) fn locked_delete_server(responses: Vec<Response>) -> Server {
    Server::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"proj-1","region":"hcm-3"}]}"#,
        )),
    )
}

pub(super) fn assert_locked_plan(server: &Server, plan: &[(&str, String)]) {
    let probe = [
        ("GET", "/accounts-api/v1/auth/userinfo".to_owned()),
        ("GET", "/v1/projects".to_owned()),
    ];
    let mut expected = probe.to_vec();
    let mut routes = std::collections::BTreeSet::new();
    for (method, path) in plan {
        if routes.insert((*method, path.as_str())) {
            expected.extend(probe.iter().cloned());
        }
        expected.push((*method, path.clone()));
    }
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, (method, path)) in heads.iter().zip(expected) {
        assert!(head.starts_with(format!("{method} {path} ").as_bytes()));
    }
}
