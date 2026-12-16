use super::*;

fn nested_object(containers: usize, leaf: &str) -> String {
    assert!(containers >= 1);
    let mut prefix = String::from(r#"{"v":"#);
    let mut suffix = String::from("}");
    for level in 1..containers {
        if level % 2 == 1 {
            prefix.push('[');
            suffix.push(']');
        } else {
            prefix.push_str(r#"{"v":"#);
            suffix.push('}');
        }
    }
    let suffix: String = suffix.chars().rev().collect();
    format!("{prefix}{leaf}{suffix}")
}

fn nested_arrays(containers: usize, leaf: &str) -> String {
    format!("{}{leaf}{}", "[".repeat(containers), "]".repeat(containers))
}

fn count_containers(json: &str) -> usize {
    json.bytes()
        .filter(|byte| matches!(byte, b'{' | b'['))
        .count()
}

fn assert_invalid_portal_response<T>(failure: Failure<T>) {
    assert!(failure.partial().is_none());
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.code(), "InvalidResponse");
    assert_eq!(api.status(), Some(200));
    assert_eq!(api.message(), "invalid portal response; body withheld");
}

#[tokio::test]
async fn user_info_preserves_extended_number_spellings_and_accessors() {
    let body = br#"{"data":{"exp":1E02,"five":1e5,"negZero":-0,"nested":{"z":[1.50,123.4567890123456789,18446744073709551616,1e400],"a":"ok","b":true,"n":null,"alt":1.5}}}"#;
    let server = Server::start(vec![response("200 OK", body)]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .get_user_info(&ctx, GetUserInfoInput::default())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_string(&output).unwrap(),
        r#"{"UserInfo":{"exp":1E02,"five":1e5,"negZero":-0,"nested":{"a":"ok","alt":1.5,"b":true,"n":null,"z":[1.50,123.4567890123456789,18446744073709551616,1e400]}}}"#
    );
    let fields = &output.user_info.fields;
    let exp = fields["exp"].as_number().unwrap();
    assert_eq!(exp.as_str(), "1E02");
    assert_eq!(exp.as_f64(), Some(100.0));
    assert_eq!(fields["exp"].as_str(), None);
    assert_eq!(fields["five"].as_number().unwrap().as_str(), "1e5");
    let neg_zero = fields["negZero"].as_number().unwrap();
    assert_eq!(neg_zero.as_str(), "-0");
    let neg_zero_f64 = neg_zero.as_f64().unwrap();
    assert_eq!(neg_zero_f64, 0.0);
    assert!(neg_zero_f64.is_sign_negative());
    let PortalValue::Object(nested) = &fields["nested"] else {
        panic!("expected nested object");
    };
    assert_eq!(nested["a"].as_str(), Some("ok"));
    assert_eq!(nested["a"].as_number(), None);
    assert_eq!(nested["b"], PortalValue::Bool(true));
    assert_eq!(nested["n"], PortalValue::default());
    let PortalValue::Array(items) = &nested["z"] else {
        panic!("expected nested array");
    };
    let spellings: Vec<_> = items
        .iter()
        .map(|item| item.as_number().unwrap().as_str())
        .collect();
    assert_eq!(
        spellings,
        vec![
            "1.50",
            "123.4567890123456789",
            "18446744073709551616",
            "1e400"
        ]
    );
    assert_eq!(items[3].as_number().unwrap().as_f64(), None);
    assert_ne!(items[0], nested["alt"]);
    assert_eq!(items[0], items[0].clone());
    assert_eq!(
        portal_number_newtype(exp),
        ("$greennode::portal-number", "1E02".to_owned())
    );
}

fn portal_number_newtype(number: &PortalNumber) -> (&'static str, String) {
    struct Probe;
    impl serde::Serializer for Probe {
        type Ok = (&'static str, String);
        type Error = serde_json::Error;
        type SerializeSeq = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeTuple = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeTupleStruct = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeTupleVariant = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeMap = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeStruct = serde::ser::Impossible<Self::Ok, Self::Error>;
        type SerializeStructVariant = serde::ser::Impossible<Self::Ok, Self::Error>;

        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            name: &'static str,
            value: &T,
        ) -> Result<Self::Ok, Self::Error> {
            Ok((name, serde_json::to_string(value)?))
        }
        fn serialize_bool(self, _: bool) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_i8(self, _: i8) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_i16(self, _: i16) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_i32(self, _: i32) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_i64(self, _: i64) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_u8(self, _: u8) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_u16(self, _: u16) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_u32(self, _: u32) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_u64(self, _: u64) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_f32(self, _: f32) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_f64(self, _: f64) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_char(self, _: char) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_str(self, _: &str) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<Self::Ok, Self::Error> {
            unreachable!()
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
            unreachable!()
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
            unreachable!()
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct, Self::Error> {
            unreachable!()
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, Self::Error> {
            unreachable!()
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
            unreachable!()
        }
        fn serialize_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStruct, Self::Error> {
            unreachable!()
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, Self::Error> {
            unreachable!()
        }
    }
    number.serialize(Probe).unwrap()
}

#[tokio::test]
async fn private_number_key_including_singleton_object_survives_in_sdk_json() {
    let body = br#"{"singleton":{"$serde_json::private::Number":"123"},"pair":{"$serde_json::private::Number":"456","real":1E02}}"#;
    let server = Server::start(vec![response("200 OK", body)]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .get_user_info(&ctx, GetUserInfoInput::default())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_string(&output).unwrap(),
        r#"{"UserInfo":{"pair":{"$serde_json::private::Number":"456","real":1E02},"singleton":{"$serde_json::private::Number":"123"}}}"#
    );
    let PortalValue::Object(singleton) = &output.user_info.fields["singleton"] else {
        panic!("expected singleton object");
    };
    assert_eq!(
        singleton["$serde_json::private::Number"].as_str(),
        Some("123")
    );
    let standalone: UserInfo =
        serde_json::from_str(r#"{"$serde_json::private::Number":"789"}"#).unwrap();
    assert_eq!(
        serde_json::to_string(&standalone).unwrap(),
        r#"{"$serde_json::private::Number":"789"}"#
    );
    assert_eq!(
        standalone.fields["$serde_json::private::Number"].as_str(),
        Some("789")
    );
}

#[tokio::test]
async fn sensitive_keys_redact_at_every_depth_while_evidence_screens_unredacted() {
    let body = br#"{"data":{"items":[{"apiToken":{"nested":123},"visible":"ok"}],"public":1E02}}"#;
    let server = Server::start(vec![response("200 OK", body)]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .get_user_info(&ctx, GetUserInfoInput::default())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_string(&output).unwrap(),
        r#"{"UserInfo":{"items":[{"apiToken":"<redacted>","visible":"ok"}],"public":1E02}}"#
    );
    assert_eq!(
        serde_json::to_string(&output.user_info.fields["items"]).unwrap(),
        r#"[{"apiToken":"<redacted>","visible":"ok"}]"#
    );
    let reflected_user = format!(
        r#"{{"data":{{"items":[{{"apiToken":"synthetic{}u002dportal-bearer"}}]}}}}"#,
        char::from(92)
    );
    let server = Server::start(vec![
        response("200 OK", reflected_user.as_bytes()),
        response("200 OK", br#"{"quotas":[{"items":[{"apiToken":1e6}]}]}"#),
    ]);
    let failure = client(&server)
        .get_user_info(&ctx, GetUserInfoInput::default())
        .await
        .unwrap_err();
    assert_invalid_portal_response(failure);
    let quota_failure = client_with_bearer(&server, "1000000")
        .list_quota_used(&ctx, ListQuotaUsedInput::default())
        .await
        .unwrap_err();
    assert_invalid_portal_response(quota_failure);
}

#[tokio::test]
async fn portal_types_withhold_data_in_debug() {
    let body = br#"{"data":{"canaryKey":"canary-secret","num":987654321,"arr":["canary-item"],"obj":{"inner":"canary-nested"}}}"#;
    let server = Server::start(vec![response("200 OK", body)]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .get_user_info(&ctx, GetUserInfoInput::default())
        .await
        .unwrap();
    let user_info = &output.user_info;
    let string_value = &user_info.fields["canaryKey"];
    let number_value = &user_info.fields["num"];
    let array_value = &user_info.fields["arr"];
    let object_value = &user_info.fields["obj"];
    let number = number_value.as_number().unwrap();
    assert_eq!(format!("{user_info:?}"), "UserInfo([REDACTED])");
    assert_eq!(format!("{user_info:#?}"), "UserInfo([REDACTED])");
    for value in [string_value, number_value, array_value, object_value] {
        assert_eq!(format!("{value:?}"), "PortalValue([REDACTED])");
        assert_eq!(format!("{value:#?}"), "PortalValue([REDACTED])");
    }
    assert_eq!(format!("{number:?}"), "PortalNumber([REDACTED])");
    assert_eq!(format!("{number:#?}"), "PortalNumber([REDACTED])");
    let rendered = format!(
        "{user_info:?} {user_info:#?} {string_value:?} {number_value:?} {array_value:?} {object_value:?} {number:?}"
    );
    for canary in [
        "canaryKey",
        "canary-secret",
        "987654321",
        "canary-item",
        "canary-nested",
    ] {
        assert!(!rendered.contains(canary));
    }
}

#[tokio::test]
async fn quota_list_normalizes_json_numbers_while_tag_quota_keeps_wire_spelling() {
    let server = Server::start(vec![
        response(
            "200 OK",
            br#"{"quotas":[{"exp":1E02,"frac":1.50,"negZero":-0,"nested":[1e5]}]}"#,
        ),
        response(
            "200 OK",
            br#"{"quota":{"exp":1E02,"frac":1.50,"negZero":-0,"nested":[1e5,1e400]}}"#,
        ),
        response("200 OK", br#"{"quotas":[{"deep":{"bad":-1e400}}]}"#),
    ]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let quotas = client
        .list_quota_used(&ctx, ListQuotaUsedInput::default())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_string(&quotas).unwrap(),
        r#"{"Items":[{"exp":100,"frac":1.5,"negZero":-0,"nested":[100000]}]}"#
    );
    let tag = client
        .get_tag_quota(&ctx, GetTagQuotaInput::default())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_string(&tag).unwrap(),
        r#"{"TagQuota":{"exp":1E02,"frac":1.50,"negZero":-0,"nested":[1e5,1e400]}}"#
    );
    let overflow = client
        .list_quota_used(&ctx, ListQuotaUsedInput::default())
        .await
        .unwrap_err();
    assert_invalid_portal_response(overflow);
}

#[test]
fn public_output_scans_portal_value_identifiers_and_exact_numbers() {
    use crate::wire::product::{
        evidence::Evidence,
        output::{FieldScan, PublicOutput},
    };

    let info: UserInfo = serde_json::from_str(r#"{"count":1E02,"projectId":9619}"#).unwrap();
    let reflects = |value: &dyn PublicOutput, secret: &str| {
        let mut evidence = Evidence::new();
        evidence.add_secret(&Secret::new(secret));
        value.public_reflects(&FieldScan::new(&evidence), false)
    };
    assert!(reflects(&info.fields["count"], "1E02"));
    assert!(!reflects(&info.fields["count"], "+02"));
    assert!(!reflects(&info.fields["count"], "100"));
    assert!(reflects(&info, "a"));
    let count_only: UserInfo = serde_json::from_str(r#"{"count":9619}"#).unwrap();
    assert!(!reflects(&count_only, "a"));
    let secret_key: UserInfo = serde_json::from_str(r#"{"toy-secret":1}"#).unwrap();
    assert!(reflects(&secret_key, "toy-secret"));
}

#[tokio::test]
async fn depth_125_retained_containers_accepted_across_portal_entry_points() {
    let deep_retained = nested_object(125, "1E02");
    assert_eq!(count_containers(&deep_retained), 125);
    let standalone: UserInfo = serde_json::from_str(&deep_retained).unwrap();
    assert_eq!(serde_json::to_string(&standalone).unwrap(), deep_retained);

    let enveloped_user = format!(r#"{{"data":{deep_retained}}}"#);
    let enveloped_tag = format!(r#"{{"quota":{deep_retained}}}"#);
    let enveloped_quotas = format!(r#"{{"quotas":[{deep_retained}]}}"#);
    assert_eq!(count_containers(&enveloped_quotas), 127);

    let server = Server::start(vec![
        response("200 OK", deep_retained.as_bytes()),
        response("200 OK", enveloped_user.as_bytes()),
        response("200 OK", enveloped_tag.as_bytes()),
        response("200 OK", enveloped_quotas.as_bytes()),
    ]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let expected_normalized = deep_retained.replace("1E02", "100");

    crate::testing::flow_check_composite_scope("portal depth 125", None, async {
        let bare_user = client
            .get_user_info(&ctx, GetUserInfoInput::default())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_string(&bare_user).unwrap(),
            format!(r#"{{"UserInfo":{deep_retained}}}"#)
        );
        let user = client
            .get_user_info(&ctx, GetUserInfoInput::default())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_string(&user).unwrap(),
            format!(r#"{{"UserInfo":{deep_retained}}}"#)
        );
        let tag = client
            .get_tag_quota(&ctx, GetTagQuotaInput::default())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_string(&tag).unwrap(),
            format!(r#"{{"TagQuota":{deep_retained}}}"#)
        );
        let quotas = client
            .list_quota_used(&ctx, ListQuotaUsedInput::default())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_string(&quotas).unwrap(),
            format!(r#"{{"Items":[{expected_normalized}]}}"#)
        );
    })
    .await;
}

#[tokio::test]
async fn depth_126_retained_containers_refused_including_empty_last_container() {
    let cases = [
        nested_object(126, "1E02"),
        nested_object(125, "{}"),
        nested_object(125, "[]"),
    ];
    for case in &cases {
        assert_eq!(count_containers(case), 126);
        assert!(serde_json::from_str::<UserInfo>(case).is_err());
    }
    let mut replies = Vec::new();
    for case in &cases {
        replies.push(response("200 OK", case.as_bytes()));
        replies.push(response(
            "200 OK",
            format!(r#"{{"data":{case}}}"#).as_bytes(),
        ));
        replies.push(response(
            "200 OK",
            format!(r#"{{"quota":{case}}}"#).as_bytes(),
        ));
        replies.push(response(
            "200 OK",
            format!(r#"{{"quotas":[{case}]}}"#).as_bytes(),
        ));
        replies.push(response("200 OK", format!("[{case}]").as_bytes()));
    }
    let server = Server::start(replies);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    crate::testing::flow_check_composite_scope("portal depth 126", None, async {
        for _ in &cases {
            assert_invalid_portal_response(
                client
                    .get_user_info(&ctx, GetUserInfoInput::default())
                    .await
                    .unwrap_err(),
            );
            assert_invalid_portal_response(
                client
                    .get_user_info(&ctx, GetUserInfoInput::default())
                    .await
                    .unwrap_err(),
            );
            assert_invalid_portal_response(
                client
                    .get_tag_quota(&ctx, GetTagQuotaInput::default())
                    .await
                    .unwrap_err(),
            );
            assert_invalid_portal_response(
                client
                    .list_quota_used(&ctx, ListQuotaUsedInput::default())
                    .await
                    .unwrap_err(),
            );
            assert_invalid_portal_response(
                client
                    .list_quota_used(&ctx, ListQuotaUsedInput::default())
                    .await
                    .unwrap_err(),
            );
        }
    })
    .await;
}

#[tokio::test]
async fn wire_tree_of_128_containers_in_discarded_field_refused() {
    let discarded_127 = nested_arrays(127, "1");
    let discarded_126 = nested_arrays(126, "1");
    let user_128 = format!(r#"{{"data":{{"ok":1}},"discarded":{discarded_127}}}"#);
    let tag_128 = format!(r#"{{"quota":{{"ok":1}},"discarded":{discarded_127}}}"#);
    let quota_128 = format!(r#"{{"quotas":[{{"ok":1}}],"discarded":{discarded_127}}}"#);
    let zone_128 = format!(r#"{{"zones":[{{"name":"z1"}}],"discarded":{discarded_127}}}"#);
    let braces = "{".repeat(200);
    let user_127 =
        format!(r#"{{"data":{{"ok":1,"text":"\"{braces}\\\""}},"discarded":{discarded_126}}}"#);
    let quota_127 = format!(r#"{{"quotas":[{{"ok":1}}],"discarded":{discarded_126}}}"#);
    let server = Server::start(vec![
        response("200 OK", user_128.as_bytes()),
        response("200 OK", tag_128.as_bytes()),
        response("200 OK", quota_128.as_bytes()),
        response("200 OK", zone_128.as_bytes()),
        response("200 OK", user_127.as_bytes()),
        response("200 OK", quota_127.as_bytes()),
    ]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    crate::testing::flow_check_composite_scope("portal discarded depth", None, async {
        assert_invalid_portal_response(
            client
                .get_user_info(&ctx, GetUserInfoInput::default())
                .await
                .unwrap_err(),
        );
        assert_invalid_portal_response(
            client
                .get_tag_quota(&ctx, GetTagQuotaInput::default())
                .await
                .unwrap_err(),
        );
        assert_invalid_portal_response(
            client
                .list_quota_used(&ctx, ListQuotaUsedInput::default())
                .await
                .unwrap_err(),
        );
        assert_invalid_portal_response(
            client
                .list_zones(&ctx, ListZonesInput::default())
                .await
                .unwrap_err(),
        );
        let user = client
            .get_user_info(&ctx, GetUserInfoInput::default())
            .await
            .unwrap();
        assert_eq!(
            user.user_info.fields["ok"]
                .as_number()
                .map(PortalNumber::as_str),
            Some("1")
        );
        let quotas = client
            .list_quota_used(&ctx, ListQuotaUsedInput::default())
            .await
            .unwrap();
        assert_eq!(
            quotas.items[0].fields["ok"]
                .as_number()
                .map(PortalNumber::as_str),
            Some("1")
        );
    })
    .await;
}
