use super::*;

const ABSENT: &str = fixture!("error_envelope_not_found");
const PADDED_ABSENT: &str = r#"{"code":"0404","success":false,"errorMsg":"bucket not found"}"#;

fn not_found() -> Response {
    response_status("404 Not Found", r#"{"message":"bucket not found"}"#)
}

#[test]
fn bucket_delete_settles_on_a_clean_404_or_a_numeric_envelope_404() {
    for absent in [not_found(), response(PADDED_ABSENT)] {
        let server = Server::start(vec![
            response(REGIONS),
            response(EMPTY),
            response(DELETE),
            absent,
        ]);
        let (status, _, stderr) = run(&args("delete-bucket", "json", &["--yes"]), &server);
        assert_eq!(
            status,
            ExitCode::SUCCESS,
            "{}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(server.requests(), 4);
    }
}

#[test]
fn bucket_setting_probe_accepts_a_clean_404_or_a_numeric_envelope_404() {
    for absent in [not_found(), response(PADDED_ABSENT)] {
        let server = Server::start(vec![response(REGIONS), response(""), absent]);
        let (status, stdout, stderr) = run(&args("get-bucket-versioning", "json", &[]), &server);
        let document: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
        assert_eq!(status, ExitCode::from(4));
        assert_eq!(document["error"]["code"], "NotFound");
        assert!(stdout.is_empty());
        assert_eq!(server.requests(), 3);
    }
}

#[test]
fn put_bucket_encryption_probes_the_bucket_after_an_empty_confirmation() {
    for (probe, code) in [
        (
            response(ABSENT),
            "storage.GetBucketEncryption: <message> (status 200)",
        ),
        (response(fixture!("get_bucket")), "response body was empty"),
    ] {
        let server = Server::start(vec![
            response(REGIONS),
            response(SET_ENCRYPTION),
            response(""),
            probe,
        ]);
        let (status, stdout, stderr) = run(
            &args("put-bucket-encryption", "json", &["--enabled=true"]),
            &server,
        );
        let document: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
        assert_ne!(status, ExitCode::SUCCESS, "{code}");
        assert!(stdout.is_empty(), "{code}");
        assert_eq!(server.requests(), 4, "{code}");
        assert!(document.to_string().contains(code), "{code}: {document}");
    }
}

#[test]
fn bucket_delete_retires_a_superseded_poll_receipt_before_credential_rotation() {
    use greennode_sdk::{CredentialsProvider, Error, Token};
    use std::future::{Future, ready};
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const ROTATED: &str = "rotated-storage-bearer-value";
    struct Rotating(AtomicUsize);
    impl CredentialsProvider for Rotating {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
            let token = if self.0.fetch_add(1, Ordering::Relaxed) < 5 {
                "toy-storage-token"
            } else {
                ROTATED
            };
            Box::pin(ready(Ok(Token::new(Secret::new(token), None))))
        }

        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(ready(Ok(())))
        }
    }

    let readable = CREATED
        .replace("<bucket>", "bucket-a")
        .replace("<account>", ROTATED);
    for still_deleting in [r#"{"code":-1,"success":false,"errorMsg":"deleting"}"#, ""] {
        let server = Server::start(vec![
            response(REGIONS),
            response(EMPTY),
            response(DELETE),
            response(&readable),
            response(still_deleting),
            response(ABSENT),
        ]);
        let (status, _, stderr) = run_with_options(
            &args("delete-bucket", "json", &["--yes"]),
            &server,
            ConfigOptions::default().with_credentials_provider(Arc::new(Rotating(0.into()))),
        );
        assert_eq!(
            status,
            ExitCode::SUCCESS,
            "{still_deleting}: {}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(server.requests(), 6, "{still_deleting}");
    }
}

#[test]
fn bucket_delete_keeps_polling_after_a_clean_400_still_deleting_reply() {
    for still_deleting in [
        r#"{"code":-1,"message":"deleting"}"#,
        r#"{"code":"EmptyResponse","message":"deleting"}"#,
    ] {
        let server = Server::start(vec![
            response(REGIONS),
            response(EMPTY),
            response(DELETE),
            response_status("400 Bad Request", still_deleting),
            response(ABSENT),
        ]);
        let (status, _, stderr) = run(&args("delete-bucket", "json", &["--yes"]), &server);
        assert_eq!(
            status,
            ExitCode::SUCCESS,
            "{still_deleting}: {}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(server.requests(), 5, "{still_deleting}");
        let deletes = server
            .heads()
            .iter()
            .filter(|head| head.starts_with(b"DELETE "))
            .count();
        assert_eq!(deletes, 1, "{still_deleting}");
    }
}
