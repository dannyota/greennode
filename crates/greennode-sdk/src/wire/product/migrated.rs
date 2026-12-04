use super::options::Sources;

const SERVICES: &[&str] = &[
    "billing",
    "backup",
    "database",
    "dns",
    "network",
    "portal",
    "pricing",
    "tagging",
    "vks",
    "cdn",
    "globalloadbalancer",
    "containerregistry",
    "volume",
    "compute",
    "monitor",
    "iam",
    "loadbalancer",
];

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
        assert!(covers("billing.GetBudget"));
        assert!(covers("backup.GetPolicy"));
        assert!(covers("database.DeleteDatabaseInstance"));
        assert!(covers("portal.GetUserInfo"));
        assert!(covers("pricing.GetQuote"));
        assert!(!covers("billingresources.GetAccount"));
        assert!(!covers("backups.GetPolicy"));
        assert!(!covers("databases.DeleteDatabaseInstance"));
        assert!(!covers("portals.GetUserInfo"));
        assert!(!covers("pricings.GetQuote"));
        assert!(!covers("database"));
        assert!(!covers("portal"));
        assert!(!covers("pricing"));
        assert!(covers("dns.CreateHostedZone"));
        assert!(!covers("not-dns.CreateHostedZone"));
        assert!(!covers("dns"));
        assert!(covers("network.GetVPC"));
        assert!(!covers("networking.GetVPC"));
        assert!(!covers("network"));
        assert!(covers("tagging.ListResourceTags"));
        assert!(covers("vks.GetCluster"));
        assert!(!covers("taggings.ListResourceTags"));
        assert!(!covers("vkss.GetCluster"));
        assert!(!covers("tagging"));
        assert!(!covers("vks"));
        assert!(covers("cdn.GetWebAccelerator"));
        assert!(!covers("not-cdn.GetWebAccelerator"));
        assert!(!covers("cdn"));
        assert!(covers("globalloadbalancer.GetLoadBalancer"));
        assert!(!covers("not-globalloadbalancer.GetLoadBalancer"));
        assert!(!covers("globalloadbalancer"));
        assert!(covers("containerregistry.ListRepositories"));
        assert!(!covers("not-containerregistry.ListRepositories"));
        assert!(!covers("containerregistry"));
        assert!(covers("volume.GetVolume"));
        assert!(!covers("volumes.GetVolume"));
        assert!(!covers("volume"));
        assert!(covers("compute.GetServer"));
        assert!(!covers("computes.GetServer"));
        assert!(!covers("compute"));
        assert!(covers("monitor.GetCheck"));
        assert!(!covers("not-monitor.GetCheck"));
        assert!(!covers("monitor"));
        assert!(covers("iam.GetUser"));
        assert!(!covers("iams.GetUser"));
        assert!(!covers("iam"));
        assert!(covers("loadbalancer.GetLoadBalancer"));
        assert!(!covers("not-loadbalancer.GetLoadBalancer"));
        assert!(!covers("loadbalancer"));
    }
}
