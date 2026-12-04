use super::*;
use crate::wire::test_server::{Response, Server};
use crate::{Config, ConfigOptions, EndpointOverrides, Secret, TestClock, Token};
use std::{
    future::{Future, ready},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Rotating(AtomicUsize);

impl crate::CredentialsProvider for Rotating {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        let bearer = if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
            "toy-first"
        } else {
            "toy-parent-bearer"
        };
        Box::pin(ready(Ok(Token::new(Secret::new(bearer), None))))
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(ready(Ok(())))
    }
}

#[tokio::test]
async fn listener_created_is_rechecked_after_the_parent_read() {
    for (note, accepted) in [("ordinary-note", true), ("toy-parent-bearer", false)] {
        let replies = [
            serde_json::json!({"data":{"uuid":"listener-1","progressStatus":"CREATED","note":note}}),
            serde_json::json!({"data":{"uuid":"lb-1","progressStatus":"CREATED","type":"LAYER4"}}),
        ].map(|value| {
            let body = value.to_string().into_bytes();
            Response::Http { status: "200 OK".into(), headers: vec![("Content-Length".into(), body.len().to_string())], body }
        });
        let server = Server::start(replies.into());
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        let config = Config::new(
            ConfigOptions::default()
                .with_project_id("proj-1".into())
                .with_region("hcm-3".into())
                .with_credentials_provider(Arc::new(Rotating(0.into())))
                .with_clock(Arc::new(clock.clone()))
                .with_endpoint_overrides(EndpointOverrides {
                    vlb: Some(format!("{}/regional/", server.origin)),
                    ..Default::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let client = Client::new(&config);
        let ctx = RequestContext::new().0;
        let ids = [("LoadBalancerID", "lb-1"), ("ListenerID", "listener-1")];
        crate::wire::product::exit::scope(async {
            let mut write =
                ChildWriter::new(&client, &ctx, "loadbalancer.CreateListener", "lb-1", &ids)
                    .unwrap();
            let target = listener_target("listener-1", &ids);
            let mut last = Listener::default();
            let future = settle(&ctx, &mut write, &target, true, &mut last);
            tokio::pin!(future);
            assert!(
                std::future::poll_fn(|cx| std::task::Poll::Ready(
                    future.as_mut().poll(cx).is_pending()
                ))
                .await
            );
            clock.advance(super::super::child_writes::INTERVAL);
            assert_eq!(future.await.is_ok(), accepted);
        })
        .await;
        assert_eq!(server.requests(), if accepted { 2 } else { 1 });
    }
}
