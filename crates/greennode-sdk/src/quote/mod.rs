pub(crate) mod catalog;
pub(crate) mod go_marshal;
pub(crate) mod input;
pub(crate) mod request;

pub(crate) fn valid_max_price(price: f64) -> bool {
    price.is_finite() && price >= 0.0
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(crate) fn check_max_price(op: &str, price: f64) -> Result<(), crate::Error> {
    if valid_max_price(price) {
        Ok(())
    } else {
        Err(
            crate::Error::new(crate::ErrorClass::InvalidInput).with_outer_detail(format!(
                "vngcloud: invalid input: {op} requires MaxPrice a non-negative, finite number"
            )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::valid_max_price;

    #[test]
    fn max_price_accepts_only_finite_nonnegative_values() {
        for price in [0.0, -0.0, 1.0, f64::MAX] {
            assert!(valid_max_price(price));
        }
        for price in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!valid_max_price(price));
        }
    }
}
