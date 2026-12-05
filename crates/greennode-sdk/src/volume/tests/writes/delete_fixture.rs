use super::*;

pub(super) fn server(responses: Vec<Response>, region: &str) -> Server {
    let project = format!(r#"{{"projects":[{{"projectId":"project-1","region":"{region}"}}]}}"#);
    Server::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some(("/server/v1/projects", &project)),
    )
}

pub(super) fn client(server: &Server, region: &str) -> Client {
    use crate::testing::{Product, with_write_loopback};
    let options = crate::ConfigOptions::default()
        .with_region(region.into())
        .with_project_id("project-1".into())
        .with_static_token(crate::Secret::new(super::super::TOKEN))
        .with_endpoint_overrides(crate::EndpointOverrides {
            vserver: Some(format!("{}/server/", server.origin)),
            ..Default::default()
        });
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&crate::Config::new(options).unwrap())
}

pub(super) fn assert_requests(server: &Server, sequences: &[(&str, &str)]) {
    let heads = server.heads();
    assert_eq!(server.requests(), sequences.len());
    assert_eq!(heads.len(), sequences.len());
    for (head, (method, path)) in heads.iter().zip(sequences) {
        let line = std::str::from_utf8(head).unwrap().lines().next().unwrap();
        let mut parts = line.split_whitespace();
        assert_eq!(parts.next(), Some(*method));
        assert_eq!(parts.next().unwrap().split('?').next(), Some(*path));
    }
}
