use std::io::{self, Write};
use std::sync::Mutex;

use serde::Serialize;
use serde_json::ser::Formatter;
use zeroize::Zeroizing;

use crate::Error;
use crate::output_number::{self, Style};
use crate::pricing::{GetQuoteOutput, PriceProperty};
use crate::wire::product::{
    evidence::{Evidence, SentCredentials},
    output::{FieldScan, PublicOutput},
    response::{ScanBudget, ScanWriter, with_budget},
};

use super::api;

#[derive(Default)]
pub(in crate::compute) struct FloatingWatch {
    quote: Mutex<Option<WatchedQuote>>,
}

struct WatchedQuote {
    quote: GetQuoteOutput,
    go_json: Zeroizing<Vec<u8>>,
}

impl FloatingWatch {
    pub(in crate::compute) fn check(&self, credentials: &SentCredentials) -> Option<Box<Error>> {
        let evidence = Evidence::from_credentials(credentials);
        let Ok(quote) = self.quote.lock() else {
            return Some(quote_invalid(&evidence));
        };
        let watched = quote.as_ref()?;
        let budget = ScanBudget::for_decision(watched.go_json.len());
        with_budget(&budget, || watched.reflects(&evidence)).then(|| quote_invalid(&evidence))
    }

    pub(in crate::compute) fn retain_quote(
        &self,
        quote: &GetQuoteOutput,
        evidence: &Evidence,
    ) -> Result<(), Box<Error>> {
        let budget = ScanBudget::new(0);
        let mut writer = ScanWriter::new(&budget);
        GoQuote::from(quote)
            .serialize(&mut serde_json::Serializer::with_formatter(
                &mut writer,
                GoJson,
            ))
            .map_err(|_| quote_invalid(evidence))?;
        let watched = WatchedQuote {
            quote: quote.clone(),
            go_json: writer.into_bytes(),
        };
        if with_budget(&budget, || watched.reflects(evidence)) {
            return Err(quote_invalid(evidence));
        }
        *self.quote.lock().map_err(|_| quote_invalid(evidence))? = Some(watched);
        Ok(())
    }
}

impl WatchedQuote {
    fn reflects(&self, evidence: &Evidence) -> bool {
        let quote = &self.quote;
        let scan = FieldScan::new(evidence);
        let number_reflects = |amount: f64| {
            amount.public_reflects(&scan, true)
                || output_number::fixed_two(amount).public_reflects(&scan, false)
        };
        !evidence.go_peer_body_screen(&self.go_json).is_clean()
            || [
                quote.optimum_price,
                quote.original_price,
                quote.discount_price,
                quote.discount_percent,
            ]
            .into_iter()
            .any(number_reflects)
            || quote.properties.iter().any(|property| {
                [
                    property.optimum_price,
                    property.monthly_price,
                    property.discount_percent,
                ]
                .into_iter()
                .chain(property.current_price)
                .any(number_reflects)
            })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct GoQuote<'a> {
    optimum_price: f64,
    original_price: f64,
    discount_price: f64,
    discount_percent: f64,
    properties: Option<&'a [PriceProperty]>,
}

impl<'a> From<&'a GetQuoteOutput> for GoQuote<'a> {
    fn from(quote: &'a GetQuoteOutput) -> Self {
        Self {
            optimum_price: quote.optimum_price,
            original_price: quote.original_price,
            discount_price: quote.discount_price,
            discount_percent: quote.discount_percent,
            properties: (!quote.properties.is_empty()).then_some(&quote.properties),
        }
    }
}

struct GoJson;

impl Formatter for GoJson {
    fn write_f64<W: Write + ?Sized>(&mut self, writer: &mut W, number: f64) -> io::Result<()> {
        let text = output_number::f64(number, Style::Json)
            .ok_or_else(|| io::Error::other("invalid quote amount"))?;
        writer.write_all(text.as_bytes())
    }

    fn write_string_fragment<W: Write + ?Sized>(
        &mut self,
        writer: &mut W,
        mut fragment: &str,
    ) -> io::Result<()> {
        while let Some(index) = fragment.find(['<', '>', '&', '\u{2028}', '\u{2029}']) {
            let (prefix, tail) = fragment.split_at(index);
            let ch = tail
                .chars()
                .next()
                .ok_or_else(|| io::Error::other("invalid quote string"))?;
            let escaped = match ch {
                '<' => br"\u003c",
                '>' => br"\u003e",
                '&' => br"\u0026",
                '\u{2028}' => br"\u2028",
                '\u{2029}' => br"\u2029",
                _ => return Err(io::Error::other("invalid quote string")),
            };
            writer.write_all(prefix.as_bytes())?;
            writer.write_all(escaped)?;
            fragment = tail
                .get(ch.len_utf8()..)
                .ok_or_else(|| io::Error::other("invalid quote string"))?;
        }
        writer.write_all(fragment.as_bytes())
    }
}

fn quote_invalid(evidence: &Evidence) -> Box<Error> {
    Box::new(api(
        "compute.CreateServer",
        None,
        "InvalidResponse",
        "invalid server response; body withheld",
        evidence,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Secret;

    #[test]
    fn retained_quote_checks_go_spelling_and_struct_field_order() {
        let watch = FloatingWatch::default();
        let quote = GetQuoteOutput {
            optimum_price: 20.0,
            original_price: 25.0,
            discount_price: 5.0,
            discount_percent: 20.0,
            properties: vec![],
        };
        watch.retain_quote(&quote, &Evidence::new()).unwrap();
        for (token, refused) in [
            ("25,\"DiscountPrice\"", true),
            ("25.0,\"DiscountPrice\"", false),
            ("\"Properties\":null", true),
        ] {
            let credentials = SentCredentials::for_test(vec![Secret::new(token)]);
            assert_eq!(watch.check(&credentials).is_some(), refused);
        }
    }

    #[test]
    fn retained_quote_checks_go_escaped_line_items() {
        let watch = FloatingWatch::default();
        let quote = GetQuoteOutput {
            properties: vec![PriceProperty {
                name: "<>&\u{2028}\u{2029}".into(),
                ..PriceProperty::default()
            }],
            ..GetQuoteOutput::default()
        };
        watch.retain_quote(&quote, &Evidence::new()).unwrap();
        let guard = watch.quote.lock().unwrap();
        let raw = &guard.as_ref().unwrap().go_json;
        assert!(std::str::from_utf8(raw).unwrap().contains(
            r#"{"Name":"\u003c\u003e\u0026\u2028\u2029","Description":"","OptimumPrice":0,"MonthlyPrice":0,"CurrentPrice":null,"DiscountPercent":0}"#
        ));
    }

    #[test]
    fn later_credentials_matching_numeric_renderings_withhold_quote() {
        let watch = FloatingWatch::default();
        let quote = GetQuoteOutput {
            optimum_price: 1.23456789e20,
            original_price: 1e-7,
            discount_price: 12345.678,
            ..GetQuoteOutput::default()
        };
        watch.retain_quote(&quote, &Evidence::new()).unwrap();
        for (index, token) in [" 1.23456789e+20 ", " 0.0000001 ", " 12345.68 "]
            .into_iter()
            .enumerate()
        {
            let credentials = SentCredentials::for_test(vec![Secret::new(token)]);
            assert!(watch.check(&credentials).is_some(), "rendering {index}");
        }
    }
}
