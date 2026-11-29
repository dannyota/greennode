use serde_json::Value;

use super::{
    Evidence, REDACTED, identifier_key, peer,
    response::{BodyMatcher, ScanBudget, ScanWriter},
};

impl Evidence {
    pub(crate) fn serialized_output_reflects(&self, value: &impl serde::Serialize) -> bool {
        let budget = super::response::active_budget().unwrap_or_else(|| ScanBudget::new(0));
        self.serialized_with_budget(value, &budget)
    }

    pub(in crate::wire::product) fn serialized_with_budget(
        &self,
        value: &impl serde::Serialize,
        budget: &ScanBudget,
    ) -> bool {
        let matcher = BodyMatcher::shared(self.credentials(), budget);
        let mut buffer = ScanWriter::new(budget);
        super::response::with_budget(budget, || {
            super::super::identifier::checking(self.credentials(), budget, || {
                serde_json::to_writer(&mut buffer, value)
            })
        })
        .is_err()
            || !peer::output_with_matcher(&matcher, buffer.bytes()).is_clean()
    }

    pub(crate) fn output_reflects(&self, value: &Value) -> bool {
        self.projection_reflects(value, false, false, &|_| false)
    }

    pub(crate) fn output_fields_reflect(&self, value: &Value) -> bool {
        self.output_fields_reflect_with(value, &|_| false)
    }

    pub(crate) fn identifier_output_reflects(&self, value: &Value) -> bool {
        self.projection_reflects(value, true, true, &|_| false)
    }

    pub(crate) fn output_fields_reflect_with(
        &self,
        value: &Value,
        number_policy: &impl Fn(&serde_json::Number) -> bool,
    ) -> bool {
        self.projection_reflects(value, false, true, number_policy)
    }

    fn projection_reflects(
        &self,
        value: &Value,
        identifier: bool,
        immutable_only: bool,
        number_policy: &impl Fn(&serde_json::Number) -> bool,
    ) -> bool {
        let current = super::response::active_budget();
        let budget = current.clone().unwrap_or_else(|| ScanBudget::new(0));
        let matcher = BodyMatcher::shared(self.credentials(), &budget);
        Projection {
            matcher: &matcher,
            credit: current.is_none(),
        }
        .reflects(value, identifier, immutable_only, number_policy)
    }

    pub(crate) fn redact(&self, value: &mut Value) -> bool {
        self.redact_projection(value, false)
    }

    pub(crate) fn redact_identifier_value(&self, value: &mut Value) -> bool {
        self.redact_projection(value, true)
    }

    fn redact_projection(&self, value: &mut Value, identifier: bool) -> bool {
        let current = super::response::active_budget();
        let budget = current.clone().unwrap_or_else(|| ScanBudget::new(0));
        let matcher = BodyMatcher::shared(self.credentials(), &budget);
        let original = Projection {
            matcher: &matcher,
            credit: current.is_none(),
        };
        let kept = Projection {
            matcher: &matcher,
            credit: false,
        };
        original.redact(value, identifier)
            && !kept.reflects(value, identifier, identifier, &|_| false)
            && !self.serialized_with_budget(&crate::model::sorted_value::sorted(value), &budget)
    }
}

struct Projection<'a> {
    matcher: &'a BodyMatcher<'a>,
    credit: bool,
}

impl Projection<'_> {
    fn reflects(
        &self,
        value: &Value,
        identifier: bool,
        immutable_only: bool,
        number_policy: &impl Fn(&serde_json::Number) -> bool,
    ) -> bool {
        if !self.matcher.budget().charge(1) {
            return true;
        }
        match value {
            Value::Array(items) => items
                .iter()
                .any(|item| self.reflects(item, identifier, immutable_only, number_policy)),
            Value::Object(map) => map.iter().any(|(key, item)| {
                (!immutable_only && self.text(key, false))
                    || (identifier && self.text(key, true))
                    || self.reflects(
                        item,
                        identifier || identifier_key(key),
                        immutable_only,
                        number_policy,
                    )
            }),
            Value::Number(number) if number_policy(number) => true,
            Value::String(_) | Value::Bool(_) | Value::Null if immutable_only && !identifier => {
                false
            }
            _ => self.scalar(value, identifier),
        }
    }

    fn redact(&self, value: &mut Value, identifier: bool) -> bool {
        if !self.matcher.budget().charge(1) {
            return false;
        }
        match value {
            Value::Array(items) => {
                return items.iter_mut().all(|item| self.redact(item, identifier));
            }
            Value::Object(map) => {
                let mut finished = true;
                map.retain(|key, item| {
                    if !finished {
                        return true;
                    }
                    let reflected = self.text(key, identifier);
                    finished = self.matcher.budget().charge(0);
                    if reflected {
                        return !finished;
                    }
                    finished = self.redact(item, identifier || identifier_key(key));
                    true
                });
                return finished;
            }
            _ if self.scalar(value, identifier) => {
                if !self.matcher.budget().charge(REDACTED.len()) {
                    return false;
                }
                *value = Value::String(REDACTED.to_owned());
            }
            _ => {}
        }
        true
    }

    fn scalar(&self, value: &Value, identifier: bool) -> bool {
        match value {
            Value::String(text) => self.text(text, identifier),
            Value::Number(number) => {
                self.text(number.as_str(), identifier)
                    || number.as_f64().is_some_and(|amount| {
                        crate::output_number::any_spelling(amount, false, |text| {
                            self.text(text, identifier)
                        })
                    })
            }
            Value::Null => self.text("null", false),
            Value::Bool(value) => self.text(if *value { "true" } else { "false" }, false),
            _ => false,
        }
    }

    fn text(&self, text: &str, identifier: bool) -> bool {
        (self.credit && !self.matcher.budget().credit(text.len()))
            || self.matcher.reflects(text.as_bytes(), identifier)
    }
}
