use super::{RawValue, Scalar, array, object, origin, scalar};
use zeroize::Zeroizing;

pub(crate) fn input<T: serde::Serialize>(value: &T, default: Option<&T>) {
    let data = Zeroizing::new(serde_json::to_vec(value).expect("origin input must serialize"));
    let baseline = default.map(|value| {
        Zeroizing::new(serde_json::to_vec(value).expect("default origin input must serialize"))
    });
    let input: &RawValue = serde_json::from_slice(&data).expect("origin input must be JSON");
    let default = baseline.as_ref().map(|bytes| {
        serde_json::from_slice::<&RawValue>(bytes).expect("default input must be JSON")
    });
    collect(input, default, default.is_some(), 0);
}

fn collect(input: &RawValue, default: Option<&RawValue>, has_baseline: bool, depth: usize) {
    assert!(depth < 128, "flow check origin nesting limit exceeded");
    if default.is_some_and(|baseline| baseline.get() == input.get()) {
        return;
    }

    match input.get().as_bytes().first() {
        Some(b'{') => {
            let baseline = default
                .filter(|value| value.get().starts_with('{'))
                .map(object);
            for (key, value) in object(input) {
                collect(
                    value,
                    baseline.as_ref().and_then(|map| map.get(&key).copied()),
                    has_baseline,
                    depth + 1,
                );
            }
        }
        Some(b'[') => {
            let baseline = default
                .filter(|value| value.get().starts_with('['))
                .map(array);
            for (index, value) in array(input).into_iter().enumerate() {
                collect(
                    value,
                    baseline
                        .as_ref()
                        .and_then(|values| values.get(index).copied()),
                    has_baseline,
                    depth + 1,
                );
            }
        }
        _ => scalar(input, |value| {
            let unset = !has_baseline
                && match value {
                    Scalar::Text(value) => value.is_empty(),
                    Scalar::Number(value) => {
                        value.split(['e', 'E']).next().is_some_and(|mantissa| {
                            mantissa
                                .bytes()
                                .all(|byte| matches!(byte, b'0' | b'.' | b'-'))
                        })
                    }
                    Scalar::Boolean(value) => value == "false",
                };
            if !unset {
                origin(value);
            }
            Ok::<(), std::convert::Infallible>(())
        })
        .expect("origin collection is infallible"),
    }
}
