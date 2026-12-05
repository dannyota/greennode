use super::*;

pub(crate) fn server(responses: Vec<Response>) -> Server {
    Server::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        None,
    )
}

pub(crate) fn client(server: &Server) -> greennode_sdk::monitor::Client {
    use greennode_sdk::testing::{Product, with_write_loopback};
    let options = greennode_sdk::ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(greennode_sdk::Secret::new("toy-management"));
    let options = with_write_loopback(Product::Monitor, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    greennode_sdk::monitor::Client::new(&greennode_sdk::Config::new(options).unwrap())
}

pub(crate) fn assert_trace(server: &Server, kind: &str, trace: &[char]) {
    let path = format!("/billing-api/v1/{kind}/quota");
    let expected: Vec<String> = trace
        .iter()
        .map(|part| match part {
            'C' => "GET /accounts-api/v1/auth/userinfo ".into(),
            'Q' => format!("GET {path} "),
            'D' => "GET /billing-api/v2/synthetic/quota-1/quota-detail ".into(),
            'X' => format!("DELETE {path} "),
            _ => panic!("invalid fixture route"),
        })
        .collect();
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, expected) in heads.iter().zip(expected) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}
