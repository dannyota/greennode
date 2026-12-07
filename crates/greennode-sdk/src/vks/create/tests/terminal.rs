use super::*;

#[tokio::test]
async fn truncated_create_response_remains_not_settled() {
    use crate::wire::test_server::{Response, Server};
    let server = Server::start(vec![Response::RawClose(
        b"HTTP/1.1 202 Accepted\r\nContent-Length: 20\r\n\r\n{}".to_vec(),
    )]);
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-token")),
    )
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    let client = Client::new(&config);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let failure = crate::wire::product::exit::finish!(
        "vks.CreateCluster",
        client.create_cluster_inner(&RequestContext::new().0, input(), &base)
    )
    .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.error().api_error().unwrap().code(), "");
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 1);
}
