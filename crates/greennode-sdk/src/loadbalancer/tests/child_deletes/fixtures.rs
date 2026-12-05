use super::*;

pub(super) struct Server {
    resource: crate::wire::test_server::Server,
}

impl Server {
    pub(super) fn start(responses: Vec<Response>) -> Self {
        Self {
            resource: crate::wire::test_server::Server::start_with_probes(
                responses,
                "/accounts-api/v1/auth/userinfo",
                r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
                Some((
                    "/v1/projects",
                    r#"{"projects":[{"projectId":"proj-1","region":"hcm-3"}]}"#,
                )),
            ),
        }
    }
    pub(super) fn oversized(status: &str) -> Response {
        crate::wire::test_server::Server::oversized(status)
    }
    pub(super) fn assert_trace(&self, route: &[char]) {
        let probe = ["GET /accounts-api/v1/auth/userinfo ", "GET /v1/projects "];
        let mut expected = probe.to_vec();
        let mut seen = std::collections::BTreeSet::new();
        for part in route {
            let request = match part {
                'P' => "GET /regional/v2/proj-1/loadBalancers/lb-1 ",
                'C' => "GET /regional/v2/proj-1/loadBalancers/lb-1/listeners/listener-1 ",
                'D' => "DELETE /regional/v2/proj-1/loadBalancers/lb-1/listeners/listener-1 ",
                'L' => "GET /regional/v2/proj-1/loadBalancers/lb-1/listeners ",
                'U' => "GET /regional/v2/proj-1/loadBalancers/lb-1/pools/pool-1 ",
                'X' => "DELETE /regional/v2/proj-1/loadBalancers/lb-1/pools/pool-1 ",
                'Q' => "GET /regional/v2/proj-1/loadBalancers/lb-1/pools ",
                _ => panic!("invalid fixture route"),
            };
            if seen.insert(request) {
                expected.extend(probe);
            }
            expected.push(request);
        }
        let heads = self.resource.heads();
        assert_eq!(self.resource.requests(), expected.len());
        assert_eq!(heads.len(), expected.len());
        for (head, request) in heads.iter().zip(expected) {
            assert!(head.starts_with(request.as_bytes()));
        }
    }
}

impl std::ops::Deref for Server {
    type Target = crate::wire::test_server::Server;
    fn deref(&self) -> &Self::Target {
        &self.resource
    }
}

fn client_with_delete_options(server: &Server, token: &str, options: ConfigOptions) -> Client {
    use crate::testing::{Product, with_write_loopback};
    let options = options
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_static_token(Secret::new(token))
        .with_endpoint_overrides(EndpointOverrides {
            vlb: Some(format!("{}/regional/", server.origin)),
            ..EndpointOverrides::default()
        });
    let options = with_write_loopback(Product::Vlb, options, &server.resource);
    let options = with_write_loopback(Product::Vserver, options, &server.resource);
    let options = with_write_loopback(Product::Dashboard, options, &server.resource);
    Client::new(&Config::new(options).unwrap())
}

pub(super) fn client(server: &Server, token: &str) -> Client {
    client_with_delete_options(server, token, ConfigOptions::default())
}

pub(super) fn settlement_client(server: &Server) -> Client {
    let clock = crate::testing::clock_advancing_on_sleep(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        child_writes::INTERVAL,
    );
    client_with_delete_options(
        server,
        CANARY,
        ConfigOptions::default().with_clock(std::sync::Arc::new(clock)),
    )
}

struct RotatingBearer {
    attempts: std::sync::atomic::AtomicUsize,
    rotates_at: usize,
    late: &'static str,
}

impl crate::CredentialsProvider for RotatingBearer {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<crate::Token, crate::Error>> + Send + 'a>,
    > {
        let selected = if self
            .attempts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            >= self.rotates_at
        {
            self.late
        } else {
            "initial-bearer"
        };
        Box::pin(async move { Ok(crate::Token::new(Secret::new(selected), None)) })
    }
    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), crate::Error>> + Send + 'a>>
    {
        Box::pin(async { Ok(()) })
    }
}

pub(super) fn rotating_client(server: &Server, rotates_at: usize, late: &'static str) -> Client {
    let clock = crate::testing::clock_advancing_on_sleep(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        std::time::Duration::from_secs(5),
    );
    let options = ConfigOptions::default()
        .with_credentials_provider(std::sync::Arc::new(RotatingBearer {
            attempts: 0.into(),
            rotates_at,
            late,
        }))
        .with_clock(std::sync::Arc::new(clock));
    client_with_delete_options(server, CANARY, options)
}
