use super::*;

#[cfg(unix)]
#[test]
fn empty_cache_path_never_creates_cache_files() {
    use std::os::unix::fs::PermissionsExt;
    for child in ["empty_cache_new_child", "empty_cache_load_child"] {
        let root = env::temp_dir().join(format!(
            "greennode-empty-cache-{}-{child}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let status = std::process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "--ignored",
                &format!("config::session::tests::regressions::{child}"),
            ])
            .env_clear()
            .current_dir(&root)
            .status()
            .unwrap();
        let mut entries = std::fs::read_dir(&root).unwrap();
        let marker = entries
            .next()
            .is_some_and(|entry| entry.is_ok_and(|entry| entry.file_name() == "executed"))
            && entries.next().is_none();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(status.success());
        assert!(marker);
    }
}

#[cfg(unix)]
async fn authenticate_without_disk_cache(mut config: Config) {
    let peer = crate::wire::test_server::Server::start(vec![response(
        "200 OK",
        None,
        r#"{"access_token":"toy-token","expires_in":120}"#,
    )]);
    let Auth::ServiceAccount(source) = &mut Arc::get_mut(&mut config.session).unwrap().auth else {
        panic!("wrong auth kind");
    };
    source.set_test_endpoint(peer.origin.clone(), peer.root_der.clone());
    assert!(config.authenticate(&RequestContext::new().0).await.is_ok());
    assert_eq!(peer.requests(), 1);
    assert!(std::fs::read_dir(".").unwrap().next().is_none());
    std::fs::write("executed", []).unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[ignore]
async fn empty_cache_new_child() {
    let config = Config::new(
        options()
            .with_service_account(service())
            .with_token_cache("cache".into())
            .with_token_cache(PathBuf::new()),
    )
    .unwrap();
    authenticate_without_disk_cache(config).await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore]
async fn empty_cache_load_child() {
    struct Empty;
    impl ConfigSource for Empty {
        fn var_os(&self, _: &OsStr) -> Option<OsString> {
            None
        }
    }
    let config = Config::load(
        &RequestContext::new().0,
        options()
            .with_service_account(service())
            .with_token_cache(PathBuf::new()),
        &Empty,
    )
    .await
    .unwrap();
    authenticate_without_disk_cache(config).await;
}

#[tokio::test]
async fn authenticate_rejects_empty_provider_token() {
    struct EmptyProvider;
    impl CredentialsProvider for EmptyProvider {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
            Box::pin(async { Ok(Token::new(Secret::new(""), None)) })
        }
        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }
    let config = Config::new(options().with_credentials_provider(Arc::new(EmptyProvider))).unwrap();
    let result = config.authenticate(&RequestContext::new().0).await;
    assert!(matches!(result, Err(error) if error.class() == ErrorClass::Auth));
}

#[test]
fn options_only_missing_credentials_are_invalid_config() {
    for opts in [
        options(),
        options().with_service_account(ServiceAccountAuth::new("toy".into(), Secret::new(""))),
        options().with_iam_user(IamUserAuth::new(
            "root".into(),
            "".into(),
            Secret::new("toy"),
        )),
    ] {
        assert!(
            matches!(Config::new(opts), Err(error) if error.class() == ErrorClass::InvalidConfig)
        );
    }
    assert!(Config::new(options().with_service_account(service())).is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn options_only_relative_cache_authenticates() {
    let path = PathBuf::from(format!(
        "target/config-relative-cache-{}",
        std::process::id()
    ));
    let peer = crate::wire::test_server::Server::start(vec![response(
        "200 OK",
        None,
        r#"{"access_token":"toy-token","expires_in":120}"#,
    )]);
    let mut config = Config::new(
        options()
            .with_service_account(service())
            .with_token_cache(path.clone()),
    )
    .unwrap();
    let Auth::ServiceAccount(source) = &mut Arc::get_mut(&mut config.session).unwrap().auth else {
        panic!("wrong auth kind");
    };
    source.set_test_endpoint(peer.origin.clone(), peer.root_der.clone());
    let result = config.authenticate(&RequestContext::new().0).await;
    let cache_created = path.join("service-account-v1").is_dir();
    let _ = std::fs::remove_dir_all(&path);
    assert!(result.is_ok());
    assert!(cache_created);
    assert_eq!(peer.requests(), 1);
}
