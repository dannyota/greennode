use super::*;

#[test]
fn timestamp_serializes_with_retained_offset() {
    let now = OffsetDateTime::UNIX_EPOCH.to_offset(UtcOffset::from_hms(7, 0, 0).unwrap());
    assert_eq!(
        serde_json::to_string(&QuotaTimestamp(now)).unwrap(),
        "\"1970-01-01T07:00:00+07:00\""
    );
}

#[test]
fn utc_view_serializes_as_utc() {
    let now = OffsetDateTime::UNIX_EPOCH.to_offset(UtcOffset::from_hms(7, 0, 0).unwrap());
    let utc = QuotaTimestamp(now).to_utc().unwrap();
    assert_eq!(
        serde_json::to_string(&utc).unwrap(),
        "\"1970-01-01T00:00:00Z\""
    );
}
