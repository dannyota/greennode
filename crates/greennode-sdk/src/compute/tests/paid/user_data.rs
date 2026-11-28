use super::*;

#[tokio::test]
async fn full_size_user_data_reaches_quote_and_create() {
    let data = "toy cloud data\n".repeat(4_369) + "!";
    assert_eq!(data.len(), 65_536);
    for create in [false, true] {
        let responses = if create {
            vec![
                response(r#"{"listData":[],"page":1,"pageSize":10,"totalPage":1,"totalItem":0}"#),
                response(r#"{"optimumPrice":20}"#),
                http(
                    "400 Bad Request",
                    r#"{"code":"DiskTypeUnavailable","message":"toy cloud data"}"#,
                ),
            ]
        } else {
            vec![response(r#"{"optimumPrice":20}"#)]
        };
        let server = TestServer::start(responses);
        let (ctx, _) = RequestContext::new();
        let input = CreateServerInput {
            user_data: Some(Secret::new(&data)),
            ssh_key_id: String::new(),
            ..server_order()
        };
        let client = server_order_client(&server);
        RequestContext::with_response_screening(async {
            if create {
                let failure = client.create_server(&ctx, input).await.unwrap_err();
                assert_eq!(
                    failure.write_dispatch(),
                    crate::WriteDispatch::MayHaveBeenSent
                );
                assert_eq!(server.requests(), 3);
                let bodies = server.bodies();
                let payload: serde_json::Value = serde_json::from_slice(&bodies[2]).unwrap();
                assert!(
                    payload["userData"]
                        .as_str()
                        .is_some_and(|value| value.len() == 87_384)
                );
                assert!(!failure.error().to_string().contains("toy cloud data"));
            } else {
                assert!(client.quote_create_server(&ctx, input).await.is_ok());
                assert_eq!(server.requests(), 1);
            }
            assert!(RequestContext::response_bytes_reflect(data.as_bytes()));
            let encoded = data_encoding::BASE64.encode(data.as_bytes());
            assert!(RequestContext::response_bytes_reflect(encoded.as_bytes()));
        })
        .await;
    }
}
