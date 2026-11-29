use serde_json::{Map, Value};

pub(super) fn valid(keys: &Map<String, Value>) -> bool {
    (keys.contains_key("data") || keys.contains_key("listData"))
        && keys
            .keys()
            .filter(|key| {
                crate::go_text::go_equal_fold(key, "data")
                    || crate::go_text::go_equal_fold(key, "listData")
            })
            .count()
            == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_folded_collection_is_ignored() {
        let keys: Map<String, Value> = serde_json::from_str(r#"{"liſtData":[]}"#).unwrap();
        assert!(!valid(&keys));
    }
}
