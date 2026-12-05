use super::*;

pub(super) fn locked_rotating(server: &Server, after: usize) -> Client {
    locked_rotating_with_late(server, after, LATE)
}

pub(super) fn locked_rotating_with_late(
    server: &Server,
    after: usize,
    late: &'static str,
) -> Client {
    let clock = PollClock(TestClock::new(time::OffsetDateTime::UNIX_EPOCH));
    delete_fixture::client_with_options(
        server,
        CANARY,
        ConfigOptions::default()
            .with_clock(Arc::new(clock))
            .with_credentials_provider(Arc::new(RotateAfter {
                calls: AtomicUsize::new(0),
                after,
                late,
            })),
    )
}
