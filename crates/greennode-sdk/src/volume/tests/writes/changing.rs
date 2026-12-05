use super::*;

pub(super) fn changing_client(server: &Server, tokens: &'static [&'static str]) -> Client {
    changing_client_mode(server, tokens, false)
}

pub(super) fn changing_client_mode(
    server: &Server,
    tokens: &'static [&'static str],
    locked: bool,
) -> Client {
    use std::{
        future::Future,
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    struct Provider(&'static [&'static str], AtomicUsize);
    impl crate::CredentialsProvider for Provider {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<crate::Token, crate::Error>> + Send + 'a>> {
            Box::pin(async move {
                let index = self.1.fetch_add(1, Ordering::Relaxed);
                let value = self.0.get(index).copied().unwrap_or("toy-last-bearer");
                Ok(crate::Token::new(crate::Secret::new(value), None))
            })
        }
        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a crate::Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }
    let options = crate::ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_credentials_provider(Arc::new(Provider(tokens, AtomicUsize::new(0))))
        .with_endpoint_overrides(crate::EndpointOverrides {
            vserver: Some(format!("{}/server/", server.origin)),
            portal: Some(format!("{}/portal/", server.origin)),
            ..Default::default()
        });
    let options = if locked {
        use crate::testing::{Product, with_write_loopback};
        let options = with_write_loopback(Product::Vserver, options, server);
        let options = with_write_loopback(Product::Portal, options, server);
        with_write_loopback(Product::Dashboard, options, server)
    } else {
        options
    };
    let config = crate::Config::new(options).unwrap();
    if !locked {
        config
            .session()
            .set_test_product_root(server.root_der.clone());
    }
    Client::new(&config)
}
