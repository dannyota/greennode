use super::*;

#[test]
fn message_shape_requires_exact_complete_id() {
    let valid =
        r#"{"message":"The volume volume-1 was not found in the requested project inventory"}"#;
    assert!(message_id_matches(valid.as_bytes(), "volume-1"));
    for body in [
        "{}",
        r#"{"message":"The volume volume-12 was not found in the requested project inventory"}"#,
        r#"{"message":"The volume volume-1 was not found in the requested project inventory","extra":1}"#,
    ] {
        assert!(!message_id_matches(body.as_bytes(), "volume-1"));
    }
}

#[test]
fn message_shape_decodes_surrogates_and_rejects_invalid_utf8() {
    let body = b"{\"message\":\"The volume volume-1 was not found in the requested project \\uD800 inventory\"}";
    assert!(message_id_matches(body, "volume-1"));
    let invalid = b"{\"message\":\"The volume volume-1 was not found in the requested project \xff inventory\"}";
    assert!(!message_id_matches(invalid, "volume-1"));
}

#[test]
fn database_shape_requires_exact_fields_and_json_media_type() {
    let valid = br#"{"code":404,"message":"not_found","errors":[{"message":"Resource not found","fieldError":null,"typeError":null,"action":null,"request":null}]}"#;
    assert!(database_absence_matches(
        valid,
        "application/json; charset=utf-8"
    ));
    assert!(!database_absence_matches(valid, "text/plain"));
    assert!(!database_absence_matches(
        br#"{"code":404,"message":"not_found","errors":[]}"#,
        "application/json"
    ));
    assert!(!database_absence_matches(br#"{"code":404,"message":"not_found","errors":[{"message":"Resource not found","fieldError":null,"fieldError":null,"typeError":null,"action":null,"request":null}]}"#, "application/json"));
}

#[test]
fn glb_shape_requires_valid_media_type_and_exact_envelope() {
    let valid = br#"{"code":"global_load_balancer_not_found","error":"not found"}"#;
    assert!(glb_absence_matches(
        valid,
        "application/json; charset=utf-8"
    ));
    assert!(glb_absence_matches(valid, "application/json; note=\"a;b\""));
    assert!(glb_absence_matches(
        valid,
        "application/json; charset = utf-8;"
    ));
    assert!(!glb_absence_matches(valid, "application/json; @@=x"));
    assert!(!glb_absence_matches(
        valid,
        r#"application/json; name="x\y"; name=xy"#
    ));
    assert!(!glb_absence_matches(valid, "text/plain"));
    assert!(!glb_absence_matches(
        br#"{"code":"global_load_balancer_not_found","error":"x","extra":1}"#,
        "application/json"
    ));
}
