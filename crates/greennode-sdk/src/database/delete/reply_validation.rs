use serde_json::Value;

pub(super) fn valid_delete_reply(body: &Value) -> bool {
    let Value::Object(object) = body else {
        return false;
    };
    object.iter().all(|(key, data)| {
        if key != "data" {
            return !crate::wire::strict_json::field_matches("data", key);
        }
        if data.is_null() {
            return true;
        }
        let Some(rows) = data.as_array() else {
            return false;
        };
        rows.iter().all(|row| match row {
            Value::Null => true,
            Value::Object(fields) => fields.iter().all(|(key, value)| {
                if crate::wire::strict_json::field_matches("success", key) {
                    key == "success" && (value.is_null() || value.is_boolean())
                } else {
                    true
                }
            }),
            _ => false,
        })
    })
}
