use super::{
    evidence::{Evidence, identifier_key},
    response::{BodyMatcher, ScanBudget, Screen},
};
use serde_json::Value;
use std::{cell::RefCell, collections::BTreeMap};
use zeroize::Zeroizing;

pub(crate) trait PublicOutput: std::fmt::Debug {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool;
}

#[derive(Clone)]
enum Operand {
    Text(Zeroizing<String>),
    Identifier(Zeroizing<String>),
}

#[derive(Clone, Default)]
pub(super) struct Operands {
    fields: Vec<Operand>,
    bytes: usize,
}

impl Operands {
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn input_bytes(&self) -> usize {
        self.fields
            .iter()
            .map(|field| match field {
                Operand::Text(value) | Operand::Identifier(value) => value.len(),
            })
            .sum()
    }

    pub(super) fn screen(&self, matcher: &BodyMatcher<'_>, history: bool) -> Screen {
        for field in &self.fields {
            let result = match field {
                Operand::Text(text) => matcher.scan(text.as_bytes(), false).then(|| {
                    if history {
                        Evidence::screen_history_text(matcher, text)
                    } else {
                        Screen::Clean
                    }
                }),
                Operand::Identifier(id) => matcher.scan(id.as_bytes(), true),
            };
            if !result.is_clean() {
                return result;
            }
        }
        Screen::Clean
    }

    fn field_bytes(text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }
        text.len()
            .saturating_add(2 * std::mem::size_of::<Operand>())
    }

    fn record(&mut self, text: &str, identifier: bool, limit: usize) -> bool {
        let bytes = Self::field_bytes(text);
        if bytes == 0 {
            return false;
        }
        let Some(total) = self
            .bytes
            .checked_add(bytes)
            .filter(|total| *total <= limit)
        else {
            return true;
        };
        let text = Zeroizing::new(text.to_owned());
        self.fields.push(if identifier {
            Operand::Identifier(text)
        } else {
            Operand::Text(text)
        });
        self.bytes = total;
        false
    }
}

pub(crate) struct FieldScan<'a>(Scan<'a>);

enum Scan<'a> {
    Screen(Box<BodyMatcher<'a>>),
    Measure(&'a ScanBudget, std::cell::Cell<usize>),
    Record(&'a ScanBudget, RefCell<Operands>, usize),
}

impl<'a> FieldScan<'a> {
    pub(crate) fn new(evidence: &'a Evidence) -> Self {
        Self(Scan::Screen(Box::new(BodyMatcher::new(
            evidence.credentials(),
            0,
        ))))
    }

    pub(super) fn shared(evidence: &'a Evidence, budget: &'a ScanBudget) -> Self {
        Self(Scan::Screen(Box::new(BodyMatcher::shared(
            evidence.credentials(),
            budget,
        ))))
    }

    fn charge(&self, units: usize) -> bool {
        match &self.0 {
            Scan::Screen(matcher) => matcher.budget().charge(units),
            Scan::Measure(budget, _) | Scan::Record(budget, _, _) => budget.charge(units),
        }
    }

    pub(super) fn measure(
        value: &(impl PublicOutput + ?Sized),
        budget: &'a ScanBudget,
    ) -> Option<usize> {
        let scan = Self(Scan::Measure(budget, std::cell::Cell::new(0)));
        if !budget.charge(1) || value.public_reflects(&scan, false) {
            return None;
        }
        match scan.0 {
            Scan::Measure(_, bytes) => Some(bytes.get()),
            _ => None,
        }
    }

    pub(super) fn record(
        value: &(impl PublicOutput + ?Sized),
        limit: usize,
        budget: &'a ScanBudget,
    ) -> Option<Operands> {
        let scan = Self(Scan::Record(budget, RefCell::default(), limit));
        if !budget.charge(1) || value.public_reflects(&scan, false) {
            return None;
        }
        match scan.0 {
            Scan::Record(_, operands, _) => Some(operands.into_inner()),
            _ => None,
        }
    }

    fn format(&self, work: usize) -> bool {
        match &self.0 {
            Scan::Screen(_) => true,
            Scan::Measure(budget, _) | Scan::Record(budget, _, _) => budget.charge(work),
        }
    }

    pub(crate) fn field<T: PublicOutput + ?Sized>(
        &self,
        value: &T,
        identifier: bool,
        wire: &str,
        output: &str,
    ) -> bool {
        !self.charge(1)
            || value.public_reflects(
                self,
                identifier || super::identifier::declared(wire, output),
            )
    }

    fn text(&self, text: &str, identifier: bool) -> bool {
        !self.check(text, identifier).is_clean()
    }

    fn check(&self, text: &str, identifier: bool) -> Screen {
        match &self.0 {
            Scan::Screen(matcher) => {
                if !matcher.budget().credit(text.len()) {
                    return Screen::Indeterminate;
                }
                matcher.scan(text.as_bytes(), identifier)
            }
            Scan::Measure(budget, bytes) => {
                let Some(total) = bytes.get().checked_add(Operands::field_bytes(text)) else {
                    return Screen::Indeterminate;
                };
                if !budget.charge(text.len().saturating_add(1)) {
                    return Screen::Indeterminate;
                }
                bytes.set(total);
                Screen::Clean
            }
            Scan::Record(budget, operands, limit) => {
                if !budget.charge(text.len().saturating_add(1))
                    || operands.borrow_mut().record(text, identifier, *limit)
                {
                    Screen::Indeterminate
                } else {
                    Screen::Clean
                }
            }
        }
    }

    fn number(&self, number: f64, text: &str, identifier: bool, include_sdk_float: bool) -> bool {
        self.text(text, identifier)
            || (number.is_finite()
                && (!self.format(48 + number.abs().log10().abs().min(324.0) as usize)
                    || crate::output_number::any_spelling(number, include_sdk_float, |spelling| {
                        spelling != text && self.text(spelling, identifier)
                    })))
    }
}

macro_rules! public_fields {
    ($name:ident $(<$item:ident>)? { $($field:ident),* $(; $($private:ident),* $(,)?)? }) => {
        crate::error::debug_record!($name $(<$item>)? { $($field,)* $($($private,)*)? });
        crate::wire::product::output::public_fields!(custom_debug $name $(<$item>)? { $($field),* $(; $($private),*)? });
    };
    (custom_debug $name:ident $(<$item:ident>)? { $($field:ident),* $(; $($private:ident),* $(,)?)? }) => {
        impl $(<$item: crate::wire::product::output::PublicOutput>)? crate::wire::product::output::PublicOutput for $name $(<$item>)? {
            fn public_reflects(&self, _scan: &crate::wire::product::output::FieldScan<'_>, _identifier: bool) -> bool {
                let Self { $($field,)* $($($private: _,)*)? } = self;
                $( _scan.field($field, _identifier, stringify!($field), stringify!($field)) || )* false
            }
        }
    };
}

pub(crate) use public_fields;

impl PublicOutput for str {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        scan.text(self, identifier)
    }
}

impl PublicOutput for String {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        scan.text(self, identifier)
    }
}

impl PublicOutput for crate::Secret {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        scan.text(self.expose_secret(), identifier)
    }
}

impl<T: PublicOutput + ?Sized> PublicOutput for &T {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        (*self).public_reflects(scan, identifier)
    }
}

impl<T: PublicOutput + ?Sized> PublicOutput for std::sync::Arc<T> {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.as_ref().public_reflects(scan, identifier)
    }
}

impl<T: PublicOutput> PublicOutput for Vec<T> {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.iter()
            .any(|value| !scan.charge(1) || value.public_reflects(scan, identifier))
    }
}

impl<T: PublicOutput> PublicOutput for Option<T> {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.as_ref()
            .is_some_and(|value| value.public_reflects(scan, identifier))
    }
}

impl<T: PublicOutput> PublicOutput for BTreeMap<String, T> {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.iter().any(|(key, value)| {
            scan.text(key, identifier)
                || value.public_reflects(scan, identifier || identifier_key(key))
        })
    }
}

impl PublicOutput for () {
    fn public_reflects(&self, _: &FieldScan<'_>, _: bool) -> bool {
        false
    }
}

macro_rules! display_values {
    ($($ty:ty),*) => {$(
        impl PublicOutput for $ty {
            fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
                !scan.format(std::mem::size_of::<Self>()) || scan.text(&self.to_string(), identifier)
            }
        }
    )*};
}

display_values!(
    bool,
    i32,
    u16,
    u32,
    f32,
    serde_json::Number,
    time::OffsetDateTime
);

macro_rules! wide_integers {
    ($($ty:ty),*) => {$(
        impl PublicOutput for $ty {
            fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
                !scan.format(48) || scan.number(*self as f64, &self.to_string(), identifier, false)
            }
        }
    )*};
}

wide_integers!(i64, u64, usize);

impl PublicOutput for f64 {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        !scan.format(32) || scan.number(*self, &self.to_string(), identifier, true)
    }
}

impl PublicOutput for Value {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        match self {
            Self::Null => scan.text("null", identifier),
            Self::Bool(value) => value.public_reflects(scan, identifier),
            Self::Number(value) => value.public_reflects(scan, identifier),
            Self::String(value) => value.public_reflects(scan, identifier),
            Self::Array(items) => items.public_reflects(scan, identifier),
            Self::Object(fields) => fields.iter().any(|(key, value)| {
                scan.text(key, identifier)
                    || value.public_reflects(scan, identifier || identifier_key(key))
            }),
        }
    }
}

impl PublicOutput for crate::portal::PortalNumber {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        scan.text(self.as_str(), identifier)
    }
}

impl PublicOutput for crate::portal::PortalValue {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        match self {
            Self::Null => scan.text("null", identifier),
            Self::Bool(value) => value.public_reflects(scan, identifier),
            Self::Number(value) => value.public_reflects(scan, identifier),
            Self::String(value) => value.public_reflects(scan, identifier),
            Self::Array(items) => items.public_reflects(scan, identifier),
            Self::Object(fields) => fields.iter().any(|(key, value)| {
                scan.text(key, identifier)
                    || value.public_reflects(scan, identifier || identifier_key(key))
            }),
        }
    }
}

impl<T: PublicOutput + ?Sized> PublicOutput for Box<T> {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.as_ref().public_reflects(scan, identifier)
    }
}

impl PublicOutput for serde_json::value::RawValue {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        !super::evidence::raw_output_with(
            self.get(),
            identifier,
            &|units| scan.charge(units),
            &|text, identifier| scan.check(text, identifier),
        )
        .is_clean()
    }
}

#[cfg(test)]
mod tests {
    use regex_lite::Regex;
    use std::{collections::BTreeSet, path::Path};

    #[test]
    fn numeric_fields_screen_and_record_their_declared_type_spellings() {
        use super::{BodyMatcher, Evidence, FieldScan, PublicOutput, ScanBudget};
        use serde_json::value::RawValue;

        let check = |value: &dyn PublicOutput, marker: &str, reflected| {
            let mut evidence = Evidence::new();
            evidence.add_secret(&crate::Secret::new(marker));
            let budget = ScanBudget::new(0);
            let scan = FieldScan::shared(&evidence, &budget);
            assert_eq!(value.public_reflects(&scan, false), reflected);
            let operands = FieldScan::record(&value, 4096, &ScanBudget::new(0)).unwrap();
            let matcher = BodyMatcher::with_work(evidence.credentials(), 4096);
            assert_eq!(!operands.screen(&matcher, false).is_clean(), reflected);
        };
        for value in [
            &403_i64 as &dyn PublicOutput,
            &403_u64,
            &403_i32,
            &403_u32,
            &403_u16,
            &403_usize,
            &Some(403_i64),
            &Some(403_u64),
            &Some(403_i32),
            &Some(403_u32),
        ] {
            check(value, "403.0", false);
            check(value, "403", true);
        }
        for value in [&403.0_f64 as &dyn PublicOutput, &Some(403.0_f64)] {
            check(value, "403.0", true);
        }
        check(&Some(9_007_199_254_740_993_i64), "9007199254740992", true);
        check(&Some(u64::MAX), "18446744073709551615", true);
        check(&Some(u64::MAX), "18446744073709552000", true);
        let raw: &RawValue = serde_json::from_str("18446744073709551617").unwrap();
        check(&raw, "18446744073709551617", true);
        check(&raw, "18446744073709552000", true);
        let raw: &RawValue = serde_json::from_str("7.8e1").unwrap();
        check(&raw, "78", true);
        check(&raw, "78.0", false);
        let raw: &RawValue = serde_json::from_str("1e400").unwrap();
        check(&raw, "1e400", true);
        check(&raw, "inf", false);
    }

    #[test]
    fn public_debug_does_not_use_flag_forwarding_derives() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let declarations = Regex::new(r"(?ms)#\[derive\(([^)]*)\)\]\n(?:(?:[ \t]*#\[[^\n]*\]|[ \t]*///[^\n]*)\n)*[ \t]*pub (?:struct|enum) ([\w$]+)").unwrap();
        fn inspect(path: &Path, declarations: &Regex) {
            for entry in path.read_dir().unwrap() {
                let file = entry.unwrap().path();
                if file.file_name().is_some_and(|name| {
                    matches!(
                        name.to_str(),
                        Some("tests" | "tests.rs" | "testing.rs" | "test_server.rs")
                    )
                }) {
                    continue;
                }
                if file.is_dir() {
                    inspect(&file, declarations);
                } else if file.extension().is_some_and(|extension| extension == "rs") {
                    let source = std::fs::read_to_string(&file).unwrap();
                    for declaration in declarations.captures_iter(&source) {
                        assert!(
                            !declaration[1].split(',').any(|name| name.trim() == "Debug"),
                            "{} {}",
                            file.display(),
                            &declaration[2]
                        );
                    }
                }
            }
        }
        inspect(&root, &declarations);
    }

    #[test]
    fn typed_output_registrations_visit_every_public_field() {
        let records =
            Regex::new(r"(?ms)^pub struct (\w+)(?:<T>)?[ \t]*\{(?:[ \t]*\}|[ \t]*\n(.*?)^\})")
                .unwrap();
        let registrations = Regex::new(
            r"(?s)public_fields!\(\s*(?:custom_debug\s+)?(\w+)(?:<T>)?\s*\{([^};]*)(?:;[^}]*)?\}\s*\)",
        )
        .unwrap();
        let public_fields = Regex::new(r"(?m)^    pub ((?:r#)?\w+)\s*:").unwrap();
        fn inspect(
            path: &Path,
            records: &Regex,
            registrations: &Regex,
            public_fields: &Regex,
        ) -> usize {
            let mut checked = 0;
            for file in std::fs::read_dir(path).unwrap() {
                let file = file.unwrap().path();
                if file.is_dir() {
                    checked += inspect(&file, records, registrations, public_fields);
                } else if file.extension().is_some_and(|extension| extension == "rs") {
                    let source = std::fs::read_to_string(&file).unwrap();
                    for registration in registrations.captures_iter(&source) {
                        let name = &registration[1];
                        let target = records
                            .captures_iter(&source)
                            .find(|record| &record[1] == name)
                            .unwrap_or_else(|| {
                                panic!("{} has no output record {name}", file.display())
                            });
                        let expected: BTreeSet<_> = public_fields
                            .captures_iter(target.get(2).map_or("", |body| body.as_str()))
                            .filter_map(|field| field.get(1).map(|name| name.as_str()))
                            .collect();
                        let visited: BTreeSet<_> = registration[2]
                            .split(',')
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .collect();
                        assert_eq!(visited, expected, "{} {name}", file.display());
                        checked += 1;
                    }
                }
            }
            checked
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        assert!(inspect(&root, &records, &registrations, &public_fields) > 100);
    }
}
