use super::*;

pub(super) fn locked_rotating(server: &Server, after: usize) -> Client {
    use crate::testing::with_write_loopback;
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_clock(crate::testing::retry_clock())
        .with_credentials_provider(Arc::new(Rotating {
            attempts: AtomicUsize::new(0),
            after,
        }));
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}
