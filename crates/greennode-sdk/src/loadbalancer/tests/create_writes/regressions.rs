use super::*;

#[tokio::test]
async fn resize_confirmation_preserves_updated_at() {
    let mut replies = Vec::from(resize_replies(""));
    replies.push(response("200 OK", r#"{"data":{"uuid":"lb-1","packageId":"package-2","progressStatus":"CREATED","updatedAt":"2025-01-02T03:04:05Z"}}"#));
    let server = Server::start(replies);
    let result = client(&server, CANARY)
        .resize_load_balancer(&RequestContext::new().0, resize(false))
        .await
        .unwrap();
    assert_eq!(result.load_balancer.updated_at, "2025-01-02T03:04:05Z");
}
