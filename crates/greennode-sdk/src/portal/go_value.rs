use serde_json::Value;

pub(super) fn sprint(value: &Value) -> Option<String> {
    let mut output = String::new();
    append(value, &mut output)?;
    Some(output)
}

fn append(value: &Value, output: &mut String) -> Option<()> {
    match value {
        Value::Null => output.push_str("<nil>"),
        Value::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
        Value::Number(value) => output.push_str(&crate::output_number::f64(
            value.as_f64()?,
            crate::output_number::Style::Key,
        )?),
        Value::String(value) => output.push_str(value),
        Value::Array(values) => {
            output.push('[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    output.push(' ');
                }
                append(value, output)?;
            }
            output.push(']');
        }
        Value::Object(values) => {
            output.push_str("map[");
            let mut fields: Vec<_> = values.iter().collect();
            fields.sort_unstable_by_key(|(key, _)| *key);
            for (index, (key, value)) in fields.into_iter().enumerate() {
                if index != 0 {
                    output.push(' ');
                }
                output.push_str(key);
                output.push(':');
                append(value, output)?;
            }
            output.push(']');
        }
    }
    Some(())
}
