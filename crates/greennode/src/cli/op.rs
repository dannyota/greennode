#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Read,
    Write,
    DestructiveWrite,
    ReadLocalReplacement,
    WriteReplacement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    pub go_type: &'static str,
    pub required: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InheritedBinding {
    pub flag: Field,
    pub input_field: &'static str,
}

pub(crate) type Execute = for<'a> fn(
    SelectedOperation,
    &'a clap::ArgMatches,
    &'a mut super::Invocation<'_>,
) -> super::dispatch::FutureResult<'a, u8>;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ParsePreflight {
    pub(crate) project: fn(&super::errors::Envelope<'_>) -> Option<super::render::Projected>,
    pub(crate) error_writer: Option<super::dispatch::ErrorWriter>,
}

#[derive(Clone, Copy, Debug)]
pub struct Handler {
    pub(crate) execute: Execute,
    pub(crate) allow_json: bool,
    pub(crate) descriptor: &'static dyn super::input::DescriptorValidation,
    pub(crate) parse_preflight: Option<ParsePreflight>,
    pub(crate) stdout_failure: Option<&'static [u8]>,
}

impl Handler {
    pub(crate) const fn new<T>(
        input: &'static super::input::InputDescriptor<T>,
        execute: Execute,
    ) -> Self {
        Self {
            execute,
            allow_json: input.allow_json,
            descriptor: input,
            parse_preflight: None,
            stdout_failure: None,
        }
    }
    pub(crate) const fn with_stdout_failure(mut self, stdout_failure: &'static [u8]) -> Self {
        self.stdout_failure = Some(stdout_failure);
        self
    }

    pub(crate) const fn with_parse_preflight(mut self, preflight: ParsePreflight) -> Self {
        self.parse_preflight = Some(preflight);
        self
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Operation {
    pub name: &'static str,
    pub sdk_operation: &'static str,
    pub short_help: &'static str,
    pub example: Option<&'static str>,
    pub presence_required_fields: &'static [&'static str],
    pub inherited_bindings: &'static [InheritedBinding],
    pub kind: Kind,
    pub flags: &'static [Field],
    pub json_fields: &'static [Field],
    pub extra_flags: &'static [Field],
    pub notes: &'static [&'static str],
    pub handler: Option<Handler>,
}

#[derive(Clone, Copy, Debug)]
pub struct Service {
    pub name: &'static str,
    pub short_help: &'static str,
    pub notes: &'static [&'static str],
    pub operations: &'static [Operation],
    pub error_rules: &'static [super::errors::Rule],
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SelectedOperation {
    pub operation: &'static Operation,
    pub error_rules: &'static [super::errors::Rule],
}

pub(crate) fn argument(field: &Field) -> clap::Arg {
    use clap::{Arg, ArgAction};
    let arg = Arg::new(field.name).long(field.name);
    if field.name == "password-file" {
        return arg.value_parser(clap::builder::OsStringValueParser::new());
    }
    match field.go_type.trim_start_matches('*') {
        "bool" => arg
            .action(ArgAction::Set)
            .num_args(0..=1)
            .require_equals(true)
            .default_missing_value("true")
            .value_parser(parse_bool),
        "[]string" => arg.action(ArgAction::Append),
        "stringArray" => arg.action(ArgAction::Append).value_name("stringArray"),
        "int" | "int64" => arg
            .action(ArgAction::Set)
            .allow_hyphen_values(true)
            .value_parser(parse_int),
        "duration" => arg
            .action(ArgAction::Set)
            .allow_hyphen_values(true)
            .value_parser(|value: &str| parse_duration(value).ok_or("invalid duration")),
        "float64" => arg
            .action(ArgAction::Set)
            .allow_hyphen_values(true)
            .value_parser(parse_float),
        _ => arg.action(ArgAction::Set),
    }
}

fn parse_duration(value: &str) -> Option<i64> {
    let negative = value.starts_with('-');
    let mut rest = value.strip_prefix(['+', '-']).unwrap_or(value);
    if rest == "0" {
        return Some(0);
    }
    if rest.is_empty() {
        return None;
    }
    let mut nanos = 0u64;
    while !rest.is_empty() {
        let digits = rest.trim_start_matches(|ch: char| ch.is_ascii_digit());
        let integer = &rest[..rest.len() - digits.len()];
        rest = digits;
        let mut fraction = "";
        if let Some(digits) = rest.strip_prefix('.') {
            rest = digits.trim_start_matches(|ch: char| ch.is_ascii_digit());
            fraction = &digits[..digits.len() - rest.len()];
        }
        if integer.is_empty() && fraction.is_empty() {
            return None;
        }
        let (unit, scale) = [
            ("ns", 1),
            ("us", 1_000),
            ("µs", 1_000),
            ("μs", 1_000),
            ("ms", 1_000_000),
            ("s", 1_000_000_000),
            ("m", 60_000_000_000),
            ("h", 3_600_000_000_000),
        ]
        .into_iter()
        .find(|(unit, _)| rest.starts_with(unit))?;
        rest = rest.strip_prefix(unit)?;
        let integer = if integer.is_empty() {
            0
        } else {
            integer.parse::<u64>().ok()?
        };
        let (fraction, denominator) = duration_fraction(fraction);
        let fractional = (fraction as f64 * (scale as f64 / denominator)) as u64;
        nanos = nanos.checked_add(integer.checked_mul(scale)?.checked_add(fractional)?)?;
    }
    i64::try_from(if negative {
        -i128::from(nanos)
    } else {
        i128::from(nanos)
    })
    .ok()
}

fn duration_fraction(digits: &str) -> (u64, f64) {
    const LIMIT: u64 = 1 << 63;
    let mut fraction = 0;
    let mut denominator = 1.0;
    for digit in digits.bytes() {
        if fraction > (LIMIT - 1) / 10 {
            break;
        }
        let next = fraction * 10 + u64::from(digit - b'0');
        if next > LIMIT {
            break;
        }
        fraction = next;
        denominator *= 10.0;
    }
    (fraction, denominator)
}

fn parse_bool(value: &str) -> Result<bool, &'static str> {
    match value {
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        _ => Err("invalid boolean"),
    }
}

fn parse_int(value: &str) -> Result<i64, &'static str> {
    let (negative, digits) = if let Some(rest) = value.strip_prefix('-') {
        (true, rest)
    } else {
        (false, value.strip_prefix('+').unwrap_or(value))
    };
    let (radix, digits, prefixed) = if let Some(rest) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (16, rest, true)
    } else if let Some(rest) = digits
        .strip_prefix("0o")
        .or_else(|| digits.strip_prefix("0O"))
    {
        (8, rest, true)
    } else if let Some(rest) = digits
        .strip_prefix("0b")
        .or_else(|| digits.strip_prefix("0B"))
    {
        (2, rest, true)
    } else if digits.len() > 1 && digits.starts_with('0') {
        (8, digits, false)
    } else {
        (10, digits, false)
    };
    let mut previous_digit = prefixed;
    let mut any_digit = false;
    let mut number = 0_i128;
    for ch in digits.chars() {
        if ch == '_' {
            if !previous_digit {
                return Err("invalid integer");
            }
            previous_digit = false;
        } else {
            let digit = ch.to_digit(radix).ok_or("invalid integer")?;
            number = number
                .checked_mul(i128::from(radix))
                .and_then(|n| n.checked_add(i128::from(digit)))
                .ok_or("invalid integer")?;
            previous_digit = true;
            any_digit = true;
        }
    }
    if !previous_digit || !any_digit {
        return Err("invalid integer");
    }
    i64::try_from(if negative { -number } else { number }).map_err(|_| "invalid integer")
}

#[expect(
    clippy::disallowed_methods,
    reason = "Go strconv.ParseFloat accepts ASCII infinity spellings"
)]
fn parse_float(value: &str) -> Result<f64, &'static str> {
    let number: f64 = value.parse().map_err(|_| "invalid number")?;
    let spelling = value.strip_prefix(['+', '-']).unwrap_or(value);
    if number.is_infinite()
        && !spelling.eq_ignore_ascii_case("inf")
        && !spelling.eq_ignore_ascii_case("infinity")
    {
        return Err("invalid number");
    }
    Ok(number)
}

#[cfg(test)]
mod tests {
    use super::{parse_float, parse_int};

    #[test]
    fn repeatable_string_array_preserves_occurrences_and_has_its_own_help_type() {
        use super::{Field, argument};
        let list = Field {
            name: "locations",
            go_type: "[]string",
            required: false,
        };
        let array = Field {
            name: "channel-id",
            go_type: "stringArray",
            required: false,
        };
        let mut cmd = clap::Command::new("check")
            .arg(argument(&list))
            .arg(argument(&array));
        let host_args = [
            "check",
            "--locations",
            "a,b",
            "--locations",
            "c",
            "--channel-id",
            "x,y",
            "--channel-id",
            "z",
        ];
        let values = cmd.clone().try_get_matches_from(host_args).unwrap();
        assert_eq!(
            values
                .get_many::<String>("locations")
                .unwrap()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["a,b", "c"]
        );
        assert_eq!(
            values
                .get_many::<String>("channel-id")
                .unwrap()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["x,y", "z"]
        );
        assert!(
            cmd.render_long_help()
                .to_string()
                .contains("--channel-id <stringArray>")
        );
        assert!(
            cmd.render_long_help()
                .to_string()
                .contains("--locations <locations>")
        );
    }

    #[test]
    fn floating_point_overflow_is_rejected() {
        assert!(parse_float("1e309").is_err());
        assert!(parse_float("-1e309").is_err());
        assert_eq!(parse_float("1e308"), Ok(1e308));
        assert_eq!(parse_float("Inf"), Ok(f64::INFINITY));
    }

    #[test]
    fn integers_follow_go_base_zero_rules() {
        for (text, expected) in [
            ("0xff", 255),
            ("-0o10", -8),
            ("0b_10", 2),
            ("012", 10),
            ("1_000", 1000),
            ("-9223372036854775808", i64::MIN),
        ] {
            assert_eq!(parse_int(text), Ok(expected));
        }
        for text in ["0x", "09", "1__0", "_1", "1_", "9223372036854775808"] {
            assert!(parse_int(text).is_err());
        }
    }
}
