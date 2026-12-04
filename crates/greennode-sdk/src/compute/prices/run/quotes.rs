use std::collections::HashMap;

use serde_json::Value;

use crate::Error;
use crate::quote::{
    catalog, input,
    request::{self, Product, Request, decode},
};
use crate::wire::product::guard::SourceSet;

use super::{OP, Run, stops};

const QUOTE: &str = "pricing.GetQuote";

impl Run<'_> {
    pub(super) async fn quotes(
        &mut self,
        reference_sources: &SourceSet,
        images: &HashMap<&str, SourceSet>,
    ) -> Result<(), Box<Error>> {
        let mut lookups = HashMap::new();
        let mut groups: Vec<(Value, Vec<usize>)> = Vec::new();
        for (index, row) in self.output.items.iter().enumerate() {
            if let Some(reference) = row.reference.as_ref() {
                let body = input::server(input::Server {
                    zone: &row.zone_id,
                    flavor: &row.flavor.flavor_id,
                    image: &reference.image_id,
                    root_size: reference.root_disk_size_gb,
                    root_type: &reference.root_disk_type_id,
                    data_size: 0,
                    data_type: "",
                    encrypted: false,
                });
                let slot = *lookups.entry(body.clone()).or_insert_with(|| {
                    let pos = groups.len();
                    groups.push((body, Vec::new()));
                    pos
                });
                if let Some(group) = groups.get_mut(slot) {
                    group.1.push(index);
                }
            }
        }
        if let Err(error) = self.catalog.preflight(groups.len()) {
            return self.record(OP, "quotes", error);
        }
        let custom = !self.input.root_disk_type_id.is_empty();
        for (body, indices) in groups {
            let mut sources = reference_sources.clone();
            for &index in &indices {
                let invalid = || request::invalid(QUOTE, 200);
                let row = self.output.items.get(index).ok_or_else(invalid)?;
                sources.extend(images.get(row.zone_id.as_str()).ok_or_else(invalid)?);
                sources.extend(self.row_sources.get(index).ok_or_else(invalid)?);
            }
            let result = self
                .catalog
                .exchange_with_sources(
                    Request {
                        operation: QUOTE,
                        template: "v1/price",
                        product: Product::Portal,
                        path: &[],
                        query: &[],
                        body: Some(&body),
                    },
                    &sources,
                )
                .await
                .and_then(|raw| {
                    raw.decode(|raw| {
                        let value = catalog::value(QUOTE, raw)?;
                        let price = decode::instance(QUOTE, &value)?;
                        if custom && !valid_root_quote(&value) {
                            return Err(request::invalid(QUOTE, 200));
                        }
                        self.catalog.rows(0)?;
                        Ok(price)
                    })
                });
            match result {
                Ok(price) => {
                    for index in indices {
                        if let Some(row) = self.output.items.get_mut(index) {
                            row.price = price.clone();
                            if row.flavor.memory > 0 {
                                row.price_per_ram_unit = price
                                    .monthly_price
                                    .map(|value| value / row.flavor.memory as f64);
                            }
                        }
                    }
                }
                Err(error) => {
                    if !self.input.allow_partial {
                        return Err(error);
                    }
                    for index in indices {
                        if let Some(row) = self.output.items.get_mut(index) {
                            row.price.status = "failed".into();
                            let key = row.key();
                            self.record_metadata(QUOTE, &key, &error);
                        }
                    }
                    self.stopped = stops(&error);
                    self.errors.push(*error);
                }
            }
            if self.stopped {
                break;
            }
        }
        Ok(())
    }
}

fn valid_root_quote(value: &Value) -> bool {
    let Some(rows) = value.get("propertiesPrice").and_then(Value::as_array) else {
        return false;
    };
    rows.len() == 2
        && rows
            .iter()
            .filter(|row| row.get("name").and_then(Value::as_str) == Some("ROOT DISK"))
            .count()
            == 1
}
