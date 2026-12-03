use super::options::Sources;

const SERVICES: &[&str] = &["tagging", "vks", "dns"];

fn covers(id: &str) -> bool {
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
    fn covers_only_the_migrated_service_prefix() {
        assert!(covers("tagging.ListResourceTags"));
        assert!(covers("vks.GetCluster"));
        assert!(!covers("taggings.ListResourceTags"));
        assert!(!covers("vkss.GetCluster"));
        assert!(!covers("tagging"));
        assert!(!covers("vks"));
        assert!(covers("dns.CreateHostedZone"));
        assert!(!covers("not-dns.CreateHostedZone"));
        assert!(!covers("dns"));
    }
}
