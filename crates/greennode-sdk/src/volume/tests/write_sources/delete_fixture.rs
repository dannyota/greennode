use super::*;

pub(super) fn delete_server(responses: Vec<Response>) -> Server {
    Server::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/server/v1/projects",
            r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
        )),
    )
}

pub(super) fn delete_client(server: &Server, tokens: Vec<&'static str>) -> Client {
    use crate::testing::{Product, with_write_loopback};
    let clock = crate::testing::clock_advancing_on_sleep(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        Duration::from_secs(2),
    );
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_clock(Arc::new(clock))
        .with_credentials_provider(Sequence::new(tokens))
        .with_endpoint_overrides(EndpointOverrides {
            vserver: Some(format!("{}/server/", server.origin)),
            ..Default::default()
        });
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

pub(super) fn assert_delete_requests(server: &Server, count: usize) {
    let expected = [
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /server/v1/projects ",
        "GET /server/v2/project-1/volumes/volume-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /server/v1/projects ",
        "DELETE /server/v2/project-1/volumes/volume-1 ",
        "GET /server/v2/project-1/volumes/volume-1 ",
        "GET /server/v2/project-1/volumes/volume-1 ",
    ];
    let heads = server.heads();
    assert_eq!(server.requests(), count);
    assert_eq!(heads.len(), count);
    for (head, expected) in heads.iter().zip(&expected[..count]) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}
