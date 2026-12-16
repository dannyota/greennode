use super::{ACTION_CREATE, ACTION_RESIZE, Client};
use crate::quote::{
    input,
    request::{self, Product, Request, decode},
};
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet},
};
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext, WriteDispatch};
use serde::Serialize;
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;

const OP: &str = "pricing.GetQuote";

/// Describes a resource to quote on the regional gateway.
#[derive(Clone)]
pub struct GetQuoteInput {
    /// Resource type sent to the quote gateway.
    pub resource_type: String,
    /// Quote action. An empty action selects `create`.
    pub action: String,
    /// Optional gateway resource details.
    pub resource_info: Option<BTreeMap<String, Value>>,
}

crate::error::debug_record!(GetQuoteInput {
    resource_type,
    action,
    resource_info
});

impl GetQuoteInput {
    /// Creates an input for the given resource type using the default action.
    pub fn new(resource_type: impl Into<String>) -> Self {
        Self {
            resource_type: resource_type.into(),
            action: String::new(),
            resource_info: None,
        }
    }
}

/// Current account quote. A negative resize amount indicates an expected credit.
#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GetQuoteOutput {
    /// Final amount.
    pub optimum_price: f64,
    /// Amount before discount.
    pub original_price: f64,
    /// Discount amount.
    pub discount_price: f64,
    /// Discount percentage.
    pub discount_percent: f64,
    /// Quote line items.
    pub properties: Vec<PriceProperty>,
}

crate::wire::product::output::public_fields!(GetQuoteOutput {
    optimum_price,
    original_price,
    discount_price,
    discount_percent,
    properties
});

/// One line of a regional quote.
#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PriceProperty {
    /// Line name.
    pub name: String,
    /// Line description.
    pub description: String,
    /// Final line amount.
    pub optimum_price: f64,
    /// Monthly line amount.
    pub monthly_price: f64,
    /// Current line amount when provided.
    pub current_price: Option<f64>,
    /// Discount percentage.
    pub discount_percent: f64,
}

crate::wire::product::output::public_fields!(PriceProperty {
    name,
    description,
    optimum_price,
    monthly_price,
    current_price,
    discount_percent
});

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Quotes a creation or resize without placing an order.
    pub async fn get_quote(
        &self,
        ctx: &RequestContext,
        input: GetQuoteInput,
    ) -> Result<GetQuoteOutput, Failure<GetQuoteOutput>> {
        crate::wire::product::exit::finish!("pricing.GetQuote", async {
            if serde_json::to_vec(&input.resource_info)
                .is_ok_and(|bytes| crate::go_json::has_reserved_key(&bytes))
            {
                return Err(Failure::new(
                    Error::new(ErrorClass::InvalidInput).with_cause(request::api(
                        "", None, "", "greennode: invalid input: pricing.GetQuote: ResourceInfo contains a reserved JSON key", false,
                    )),
                    None,
                    WriteDispatch::NotAWrite,
                ));
            }
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(
                &(
                    &input.resource_type,
                    &input.action,
                    input
                        .resource_info
                        .iter()
                        .flat_map(|info| info.iter())
                        .filter(|(key, value)| {
                            crate::quote::input::origin_resource_field(key)
                                && matches!(
                                    value,
                                    Value::String(_) | Value::Number(_) | Value::Bool(_)
                                )
                        })
                        .map(|(_, value)| value)
                        .collect::<Vec<_>>(),
                ),
                None,
            );
            self.quote_with_evidence(ctx, input, &mut Evidence::new())
                .await
        })
    }

    pub(crate) async fn quote_with_evidence(
        &self,
        ctx: &RequestContext,
        input: GetQuoteInput,
        evidence: &mut Evidence,
    ) -> Result<GetQuoteOutput, Failure<GetQuoteOutput>> {
        self.quote(ctx, input, evidence, false, &SourceSet::default())
            .await
    }

    pub(crate) async fn quote_with_sources(
        &self,
        ctx: &RequestContext,
        input: GetQuoteInput,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<GetQuoteOutput, Failure<GetQuoteOutput>> {
        self.quote(ctx, input, evidence, false, sources).await
    }

    pub(crate) async fn quote_source(
        &self,
        ctx: &RequestContext,
        input: GetQuoteInput,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<Guarded<GetQuoteOutput>, Failure<GetQuoteOutput>> {
        self.compute_quote_source(ctx, input, evidence, false, sources)
            .await
    }

    pub(crate) async fn compute_quote_source(
        &self,
        ctx: &RequestContext,
        input: GetQuoteInput,
        evidence: &mut Evidence,
        require_totals: bool,
        sources: &SourceSet,
    ) -> Result<Guarded<GetQuoteOutput>, Failure<GetQuoteOutput>> {
        let failure = |error| Failure::new(error, None, WriteDispatch::NotAWrite);
        if input.resource_type.is_empty() {
            return Err(failure(Error::new(ErrorClass::InvalidInput).with_cause(
                request::api(
                    "",
                    None,
                    "",
                    "greennode: invalid input: pricing.GetQuote: ResourceType is required",
                    false,
                ),
            )));
        }
        let action = if input.action.is_empty() {
            ACTION_CREATE
        } else {
            &input.action
        };
        let body = input::regional(&input.resource_type, action, input.resource_info.as_ref());
        let request = Request {
            operation: OP,
            template: "v1/price",
            product: Product::Portal,
            path: &[],
            query: &[],
            body: Some(&body),
        };
        let raw = request::exchange_direct_response_with_sources(
            &self.session,
            ctx,
            evidence,
            request,
            sources,
        )
        .await
        .map_err(|error| Box::new(evidence.screen_error(*error)));
        let numeric = evidence.credentials().has_numeric_product_credential();
        let result = match raw {
            Err(error) => {
                let api = error.api_error();
                let observed = api.and_then(ApiError::observed_status);
                if numeric || observed.is_some_and(|status| (200..400).contains(&status)) {
                    Err(failure(
                        decode::invalid_quote(OP, observed)
                            .retain_status_visibility(api)
                            .with_cause(*error),
                    ))
                } else {
                    Err(failure(*error))
                }
            }
            Ok(reply) => reply
                .decode_source(evidence, |body| {
                    let invalid = || Box::new(decode::invalid_quote(OP, Some(200)));
                    if numeric || body.len() > (1 << 20) || !reply.reflection.is_clean() {
                        return Err(invalid());
                    }
                    let text = crate::model::wire::go_json(body);
                    let raw =
                        serde_json::from_str::<Box<RawValue>>(&text).map_err(|_| invalid())?;
                    if crate::wire::strict_json::validate(text.as_bytes(), &[], text.len()).is_err()
                    {
                        return Err(invalid());
                    }
                    let value = crate::quote::catalog::value(OP, &raw).map_err(|_| invalid())?;
                    let output = project(&value, action, require_totals).map_err(|_| invalid())?;
                    if !serde_json::to_value(&output)
                        .is_ok_and(|value| !evidence.output_reflects(&value))
                    {
                        return Err(invalid());
                    }
                    Ok(output)
                })
                .map_err(|error| failure(*error)),
        };
        result.map_err(|failed| {
            let (error, partial, dispatch) = failed.into_parts();
            Failure::new(
                error.screen_api(&|text| evidence.text_reflects(text)),
                partial,
                dispatch,
            )
        })
    }

    async fn quote(
        &self,
        ctx: &RequestContext,
        input: GetQuoteInput,
        evidence: &mut Evidence,
        require_totals: bool,
        sources: &SourceSet,
    ) -> Result<GetQuoteOutput, Failure<GetQuoteOutput>> {
        let failure = |error| Failure::new(error, None, WriteDispatch::NotAWrite);
        if input.resource_type.is_empty() {
            return Err(failure(Error::new(ErrorClass::InvalidInput).with_cause(
                request::api(
                    "",
                    None,
                    "",
                    "greennode: invalid input: pricing.GetQuote: ResourceType is required",
                    false,
                ),
            )));
        }
        let action = if input.action.is_empty() {
            ACTION_CREATE
        } else {
            &input.action
        };
        let body = input::regional(&input.resource_type, action, input.resource_info.as_ref());
        let request = Request {
            operation: OP,
            template: "v1/price",
            product: Product::Portal,
            path: &[],
            query: &[],
            body: Some(&body),
        };
        let raw = request::exchange_with_sources_and_attempt(
            &self.session,
            ctx,
            evidence,
            request,
            sources,
            None,
        )
        .await
        .map_err(|error| Box::new(evidence.screen_error(*error)));
        let numeric = evidence.credentials().has_numeric_product_credential();
        let result = match raw {
            Err(error) => {
                let api = error.api_error();
                let observed = api.and_then(ApiError::observed_status);
                if numeric || observed.is_some_and(|status| (200..400).contains(&status)) {
                    Err(failure(
                        decode::invalid_quote(OP, observed)
                            .retain_status_visibility(api)
                            .with_cause(*error),
                    ))
                } else {
                    Err(failure(*error))
                }
            }
            Ok(raw) => raw
                .decode(|raw| {
                    if numeric {
                        return Err(Box::new(decode::invalid_quote(OP, Some(200))));
                    }
                    let output = crate::quote::catalog::value(OP, raw)
                        .ok()
                        .and_then(|value| project(&value, action, require_totals).ok());
                    let output = output.filter(|result| {
                        serde_json::to_value(result)
                            .is_ok_and(|value| !evidence.output_reflects(&value))
                    });
                    output.ok_or_else(|| Box::new(decode::invalid_quote(OP, Some(200))))
                })
                .map_err(|error| failure(*error)),
        };
        result.map_err(|failed| {
            let (error, partial, dispatch) = failed.into_parts();
            Failure::new(
                error.screen_api(&|text| evidence.text_reflects(text)),
                partial,
                dispatch,
            )
        })
    }
}

fn redact_marker(value: String) -> String {
    if crate::wire::product::response::has_credential_marker(&value) {
        "[redacted]".into()
    } else {
        value
    }
}

fn project(raw: &Value, action: &str, require_totals: bool) -> Result<GetQuoteOutput, Box<Error>> {
    let obj = decode::quote_object(OP, raw)?;
    let amount = |name| match decode::numeric(OP, obj, name)? {
        Some(amount) => Ok(amount),
        None if require_totals => Err(Box::new(decode::invalid_quote(OP, Some(200)))),
        None => Ok(0.0),
    };
    let optimum_price = decode::numeric(OP, obj, "optimumPrice")?
        .filter(|amount| *amount >= 0.0 || action == ACTION_RESIZE || require_totals)
        .ok_or_else(|| Box::new(decode::invalid_quote(OP, Some(200))))?;
    let properties = decode::properties(OP, obj)?
        .iter()
        .map(|row| {
            if row.is_null() {
                return Ok(PriceProperty::default());
            }
            let line = decode::line(OP, row)?;
            let amount = |name| decode::numeric(OP, line, name).map(Option::unwrap_or_default);
            Ok(PriceProperty {
                name: redact_marker(decode::string(OP, line, "name")?),
                description: redact_marker(decode::string(OP, line, "description")?),
                optimum_price: amount("optimumPrice")?,
                monthly_price: amount("monthlyPrice")?,
                current_price: decode::numeric(OP, line, "currentPrice")?,
                discount_percent: amount("discountPercent")?,
            })
        })
        .collect::<Result<_, Box<Error>>>()?;
    Ok(GetQuoteOutput {
        optimum_price,
        original_price: amount("originalPrice")?,
        discount_price: amount("discountPrice")?,
        discount_percent: amount("discountPercent")?,
        properties,
    })
}
