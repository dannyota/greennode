use super::options::Sources;

const SERVICES: &[&str] = &["network"];

fn covers(id: &str) -> bool {
    id.split_once('.')
        .is_some_and(|(service, _)| SERVICES.contains(&service))
}

pub(super) fn assert_not_legacy(id: &str, sources: &Sources<'_>) {
    assert!(
        !(matches!(sources, Sources::Legacy) && covers(id)),
        "legacy dispatch for migrated operation {}",
        id
    );
}

#[cfg(test)]
mod tests {
    use super::covers;

    #[test]
    fn covers_only_the_migrated_service_prefix() {
        assert!(covers("network.GetVPC"));
        assert!(!covers("networking.GetVPC"));
        assert!(!covers("network"));
    }
}
