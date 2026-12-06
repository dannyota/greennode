use super::*;

#[tokio::test]
async fn truncated_bucket_probe_preserves_original_empty_setting_read_failure() {
    truncated_bucket_probe_preserves_original_empty_setting_failure(false).await;
}

#[tokio::test]
async fn truncated_bucket_probe_preserves_original_empty_setting_write_failure() {
    truncated_bucket_probe_preserves_original_empty_setting_failure(true).await;
}

async fn truncated_bucket_probe_preserves_original_empty_setting_failure(write: bool) {
    {
        let server = Server::start(vec![
            response(REGIONS),
            response(""),
            Response::RawClose(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
        ]);
        let api = client(&server);
        let (error, dispatch) = if write {
            let (error, _, dispatch) = api
                .put_bucket_policy(
                    &RequestContext::new().0,
                    PutBucketPolicyInput {
                        project_id: project(),
                        bucket: target(),
                        policy: POLICY.into(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err()
                .into_parts();
            (error, dispatch)
        } else {
            let (error, _, dispatch) = api
                .get_bucket_policy(
                    &RequestContext::new().0,
                    GetBucketPolicyInput {
                        project_id: project(),
                        bucket: target(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err()
                .into_parts();
            (error, dispatch)
        };
        assert_eq!(server.requests(), 3);
        assert_eq!(
            dispatch,
            if write {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotAWrite
            }
        );
        assert_eq!(error.class(), greennode_sdk::ErrorClass::Api);
        assert_eq!(error.api_error().unwrap().code(), "EmptyResponse");
    }
}

#[tokio::test]
async fn truncated_bucket_setting_reply_stops_before_probe() {
    for write in [false, true] {
        let server = Server::start(vec![
            response(REGIONS),
            Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
        ]);
        let api = client(&server);
        let (error, dispatch) = if write {
            let (error, _, dispatch) = api
                .put_bucket_policy(
                    &RequestContext::new().0,
                    PutBucketPolicyInput {
                        project_id: project(),
                        bucket: target(),
                        policy: POLICY.into(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err()
                .into_parts();
            (error, dispatch)
        } else {
            let (error, _, dispatch) = api
                .get_bucket_policy(
                    &RequestContext::new().0,
                    GetBucketPolicyInput {
                        project_id: project(),
                        bucket: target(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err()
                .into_parts();
            (error, dispatch)
        };
        assert_eq!(server.requests(), 2);
        assert_eq!(
            dispatch,
            if write {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotAWrite
            }
        );
        assert_eq!(error.class(), greennode_sdk::ErrorClass::Api);
        assert_eq!(error.api_error().unwrap().code(), "");
    }
}
