use super::*;

#[test]
fn non_project_target_ignores_session_project_change() {
    let lock = TargetLock::new(
        request(
            "monitor.DeleteNotificationQuota",
            Method::GET,
            "billing-api/v1/email/quota",
            "billing-api/v1/email/quota",
        )
        .without_project(),
        vec![request(
            "iam.GetCallerIdentity",
            Method::GET,
            "accounts-api/v1/auth/userinfo",
            "accounts-api/v1/auth/userinfo",
        )],
        request(
            "monitor.DeleteNotificationQuota",
            Method::DELETE,
            "billing-api/v1/email/quota",
            "billing-api/v1/email/quota",
        )
        .without_project(),
        vec![
            request(
                "monitor.DeleteNotificationQuota",
                Method::GET,
                "billing-api/v1/email/quota",
                "billing-api/v1/email/quota",
            )
            .without_project(),
        ],
        ("hcm-3", "monitor", None, false),
    )
    .unwrap();
    {
        let mut state = lock.state.lock().unwrap();
        state.active = true;
        state.origin_project = None;
    }
    let discovery = crate::discovery::Discovery::new(Some("project-2".into()), "hcm-3");
    assert!(lock.before_credential(Some(&discovery)).is_ok());
    lock.mark_verified_for_test(
        "monitor.DeleteNotificationQuota",
        Method::GET,
        "billing-api/v1/email/quota",
    );
    let url = Url::parse("https://example.invalid/billing-api/v1/email/quota").unwrap();
    assert!(
        lock.check(
            (
                "monitor.DeleteNotificationQuota",
                &Method::GET,
                "billing-api/v1/email/quota",
                &url,
                &[]
            ),
            &Secret::new("toy"),
            Some(&SourceSet::default()),
            Some(&discovery),
            true
        )
        .is_ok()
    );
}

#[test]
fn changed_project_revokes_before_credential_selection() {
    let lock = lock();
    {
        let mut state = lock.state.lock().unwrap();
        state.active = true;
        state.origin_project = Some(Some("project-1".into()));
    }
    let discovery = crate::discovery::Discovery::new(Some("project-2".into()), "hcm-3");
    assert!(lock.before_credential(Some(&discovery)).is_err());
    assert!(lock.before_credential(None).is_err());
}

#[test]
fn a_cluster_lock_keeps_session_project_revocation_after_the_original_project_returns() {
    let lock = lock();
    {
        let mut state = lock.state.lock().unwrap();
        state.active = true;
        state.origin_project = Some(Some("project-1".into()));
    }
    let original = crate::discovery::Discovery::new(Some("project-1".into()), "hcm-3");
    let changed = crate::discovery::Discovery::new(Some("project-2".into()), "hcm-3");
    assert!(lock.before_credential(Some(&original)).is_ok());
    assert!(lock.before_credential(Some(&changed)).is_err());
    assert!(lock.before_credential(Some(&original)).is_err());
}

fn volume_project_lock() -> TargetLock {
    let detail = request(
        "volume.GetVolume",
        Method::GET,
        "v2/{}/volumes/{}",
        "v2/project-1/volumes/volume-1",
    );
    TargetLock::new(
        detail.clone(),
        vec![
            request(
                "iam.GetCallerIdentity",
                Method::GET,
                "accounts-api/v1/auth/userinfo",
                "accounts-api/v1/auth/userinfo",
            ),
            request(
                "project.ListProjects",
                Method::GET,
                "v1/projects",
                "v1/projects",
            ),
        ],
        request(
            "volume.DeleteVolume",
            Method::DELETE,
            "v2/{}/volumes/{}",
            "v2/project-1/volumes/volume-1",
        ),
        vec![detail],
        (
            "hcm-3",
            "vserver",
            Some(("project-1".into(), "hcm-3".into())),
            true,
        ),
    )
    .unwrap()
}

#[test]
fn project_binding_is_an_explicit_choice_before_verification() {
    let changed = crate::discovery::Discovery::new(Some("project-2".into()), "hcm-3");
    let ordinary = volume_project_lock();
    {
        let mut state = ordinary.state.lock().unwrap();
        state.active = true;
        state.origin_project = Some(Some("project-1".into()));
    }
    assert!(ordinary.before_credential(Some(&changed)).is_err());
    assert!(ordinary.with_verified_project("project-1").is_err());

    let bound = volume_project_lock()
        .with_verified_project("project-1")
        .unwrap();
    {
        let mut state = bound.state.lock().unwrap();
        state.active = true;
        state.origin_project = Some(Some("project-1".into()));
    }
    assert!(bound.before_credential(Some(&changed)).is_ok());
    assert!(bound.with_verified_project("project-1").is_err());
}

#[test]
fn project_scope_must_match_for_preflight_and_write() {
    let read = request(
        "monitor.DeleteNotificationQuota",
        Method::GET,
        "billing-api/v1/email/quota",
        "billing-api/v1/email/quota",
    )
    .without_project();
    let write = request(
        "monitor.DeleteNotificationQuota",
        Method::DELETE,
        "billing-api/v1/email/quota",
        "billing-api/v1/email/quota",
    );
    let caller = request(
        "iam.GetCallerIdentity",
        Method::GET,
        "accounts-api/v1/auth/userinfo",
        "accounts-api/v1/auth/userinfo",
    );
    assert!(
        TargetLock::new(
            read,
            vec![caller],
            write,
            vec![],
            ("hcm-3", "monitor", None, false)
        )
        .is_err()
    );
}

#[test]
fn project_scoped_target_refuses_session_project_change_during_check() {
    let lock = lock();
    {
        let mut state = lock.state.lock().unwrap();
        state.active = true;
        state.origin_project = Some(Some("project-1".into()));
    }
    lock.mark_verified_for_test("vks.GetCluster", Method::GET, "v1/clusters/{}");
    let original = crate::discovery::Discovery::new(Some("project-1".into()), "hcm-3");
    let discovery = crate::discovery::Discovery::new(Some("project-2".into()), "hcm-3");
    let url = Url::parse("https://example.invalid/v1/clusters/cluster-1").unwrap();
    let target = (
        "vks.GetCluster",
        &Method::GET,
        "v1/clusters/{}",
        &url,
        &[][..],
    );
    assert!(
        lock.check(
            target,
            &Secret::new("toy"),
            Some(&SourceSet::default()),
            Some(&original),
            true
        )
        .is_ok()
    );
    assert!(
        lock.check(
            target,
            &Secret::new("toy"),
            Some(&SourceSet::default()),
            Some(&discovery),
            true
        )
        .is_err()
    );
}
