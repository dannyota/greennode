pub(super) fn default_string(value: &mut String, fallback: &str) {
    if value.is_empty() {
        value.push_str(fallback);
    }
}

pub(super) fn default_int(value: i64, fallback: i64) -> i64 {
    if value == 0 { fallback } else { value }
}
