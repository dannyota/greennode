use super::options::Sources;

const SERVICES: &[&str] = &["dns", "globalloadbalancer", "containerregistry"];

pub(super) fn covers(id: &str) -> bool {
    id.split_once('.')
        .is_some_and(|(service, _)| SERVICES.contains(&service))
}

pub(super) fn assert_not_legacy(id: &str, sources: &Sources<'_>) {
    assert!(
        !(matches!(sources, Sources::Legacy) && covers(id)),
        "legacy dispatch for a migrated operation"
    );
}

#[cfg(test)]
mod tests {
    use super::covers;

    #[test]
    fn covers_only_named_service_prefixes() {
        assert!(covers("dns.CreateHostedZone"));
        assert!(!covers("not-dns.CreateHostedZone"));
        assert!(!covers("dns"));
        assert!(covers("globalloadbalancer.GetLoadBalancer"));
        assert!(!covers("not-globalloadbalancer.GetLoadBalancer"));
        assert!(!covers("globalloadbalancer"));
        assert!(covers("containerregistry.ListRepositories"));
        assert!(!covers("not-containerregistry.ListRepositories"));
        assert!(!covers("containerregistry"));
    }
}
