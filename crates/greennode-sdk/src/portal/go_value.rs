use super::PortalValue;

pub(super) fn sprint(value: &PortalValue) -> Option<String> {
    let mut output = String::new();
    append(value, &mut output)?;
    Some(output)
}

fn append(value: &PortalValue, output: &mut String) -> Option<()> {
    match value {
        PortalValue::Null => output.push_str("<nil>"),
        PortalValue::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
        PortalValue::Number(value) => output.push_str(&crate::output_number::f64(
            value.as_f64()?,
            crate::output_number::Style::Key,
        )?),
        PortalValue::String(value) => output.push_str(value),
        PortalValue::Array(values) => {
            output.push('[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    output.push(' ');
                }
                append(value, output)?;
            }
            output.push(']');
        }
        PortalValue::Object(values) => {
            output.push_str("map[");
            for (index, (key, value)) in values.iter().enumerate() {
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
