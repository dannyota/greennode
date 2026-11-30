use std::{cmp::Ordering, io::Write};

use clap::ArgMatches;
use greennode_sdk::storage::{
    CreateProjectInput, ListProjectTypesInput, ListStoragePricesInput, StoragePrice,
};
use greennode_sdk::{Config, RequestContext, output_number};

use crate::cli::dispatch::{ExecutionFailure, ExecutionResult, Format, FutureResult, OutputView};
use crate::cli::render::{self, Value, escape};

use super::*;

const TYPES: InputDescriptor<ListProjectTypesInput> =
    descriptor(ListProjectTypesInput::default, &[region!()]);

pub(super) const LIST_TYPES: Operation = read!(
    "list-project-types",
    "storage.ListProjectTypes",
    "List project types",
    list_project_types,
    TYPES,
    &[],
    &[REGION],
    &[],
    &[
        "`Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`. Prices are VND per month for one month. Shows each type's monthly price at the region's minimum quota, plus the minimum and maximum quota in GB. Prices are VND totals that include VAT; the API gives no VAT breakdown."
    ]
);

const REQUIRED_TYPE: Field = field("type", "string", true);
const REQUIRED_QUOTA: Field = field("quota-gb", "int64", true);
const TYPE: Field = field("type", "string", false);
const QUOTA: Field = field("quota-gb", "int64", false);
const MAX_REQUESTS: Field = field("max-requests", "int", false);
const ALLOW_PARTIAL: Field = field("allow-partial", "bool", false);
const SORT: Field = field("sort-by", "string", false);
const DESCENDING: Field = field("descending", "bool", false);

macro_rules! input {
    ($name:expr, $flag:ident, $extract:ident, $ty:ty, $($member:ident).+, $required:expr) => {
        InputField {
            json_name: $name, flag: Some($flag), secret: false, nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                input.$($member).+ = value.$extract().ok_or(())?.to_owned();
                Ok(())
            }),
            set_flag: Some(|input, matches| {
                input.$($member).+ = matches.get_one::<$ty>($flag.name).ok_or(())?.to_owned();
                Ok(())
            }),
            requirement: $required,
        }
    };
    ($name:literal, $extract:ident, $member:ident) => {
        InputField {
            json_name: $name, flag: None, secret: false, nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                input.$member = value.$extract().ok_or(())?.to_owned();
                Ok(())
            }),
            set_flag: None,
            requirement: Requirement::Optional,
        }
    };
}

const QUOTE: InputDescriptor<CreateProjectInput> = descriptor(
    || CreateProjectInput::new("", 0),
    &[
        region!(),
        input!("Name", as_str, name),
        input!(
            "Type",
            REQUIRED_TYPE,
            as_str,
            String,
            type_name,
            Requirement::Nonzero(|input| !input.type_name.is_empty())
        ),
        input!(
            "QuotaGB",
            REQUIRED_QUOTA,
            as_i64,
            i64,
            quota_gb,
            Requirement::Nonzero(|input| input.quota_gb != 0)
        ),
        input!("MaxPrice", as_f64, max_price),
        input!("NoWait", as_bool, no_wait),
    ],
);

pub(super) const QUOTE_PROJECT: Operation = read!(
    "quote-create-project",
    "storage.QuoteCreateProject",
    "Quote create project",
    quote_create_project,
    QUOTE,
    &[REQUIRED_TYPE, REQUIRED_QUOTA],
    &[
        REGION,
        field("Name", "string", false),
        field("MaxPrice", "float64", false),
        field("NoWait", "bool", false)
    ],
    &[],
    &[
        "`Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`. Prices are VND per month for one month. `quote-create-project --type Gold --quota-gb 30` prices a package without ordering. The quota must be within the region's limits. The type is the catalog `Name`, such as `Gold` or `Instant-Archive-2`. `Name`, `MaxPrice`, and `NoWait` apply only to purchase and are ignored in JSON input. Example: `greennode storage quote-create-project --region hcm-3 --type Gold --quota-gb 30`. Prices are VND totals that include VAT; the API gives no VAT breakdown."
    ]
);

#[derive(Clone, Default)]
struct Prices {
    sdk: ListStoragePricesInput,
    sort: String,
    descending: bool,
}

const PRICES: InputDescriptor<Prices> = InputDescriptor {
    pre_guard: Some(price_guard),
    ..descriptor(
        Prices::default,
        &[
            InputField {
                json_name: "Region",
                flag: None,
                secret: false,
                nullable: false,
                set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                    input.sdk.region = value.as_str().ok_or(())?.to_owned();
                    Ok(())
                }),
                set_flag: None,
                requirement: Requirement::Optional,
            },
            input!(
                "Type",
                TYPE,
                as_str,
                String,
                sdk.type_name,
                Requirement::Optional
            ),
            input!(
                "QuotaGB",
                QUOTA,
                as_i64,
                i64,
                sdk.quota_gb,
                Requirement::Optional
            ),
            input!(
                "MaxRequests",
                MAX_REQUESTS,
                as_i64,
                i64,
                sdk.max_requests,
                Requirement::Optional
            ),
            input!(
                "AllowPartial",
                ALLOW_PARTIAL,
                as_bool,
                bool,
                sdk.allow_partial,
                Requirement::Optional
            ),
            input!("", SORT, as_str, String, sort, Requirement::Optional),
            input!(
                "",
                DESCENDING,
                as_bool,
                bool,
                descending,
                Requirement::Optional
            ),
        ],
    )
};

fn price_guard(matches: &ArgMatches, json: Option<&str>) -> Result<(), InputError> {
    if json == Some("file://") {
        return Err(InputError("--cli-input-json: cannot open file"));
    }
    if matches
        .get_one::<String>("sort-by")
        .is_some_and(|key| !matches!(key.as_str(), "" | "name" | "monthly-price" | "unit-price"))
    {
        return Err(InputError(
            "--sort-by must be name, monthly-price, or unit-price",
        ));
    }
    Ok(())
}

pub(super) const LIST_PRICES: Operation = Operation {
    name: "list-storage-prices",
    sdk_operation: "storage.ListStoragePrices",
    short_help: "List storage prices",
    example: Some("greennode storage list-storage-prices --type <type> --quota-gb <quota-gb>"),
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::Read,
    flags: &[TYPE, QUOTA, MAX_REQUESTS, ALLOW_PARTIAL, SORT, DESCENDING],
    json_fields: &[REGION],
    extra_flags: &[],
    notes: &[
        "Returns Items and Metadata for account-scoped monthly quotes. Unknown costs remain null in JSON and print unknown in table/text. Price per GB is the effective rate at the quoted size, not a marginal tariff. Table/text notes print on stderr. With --allow-partial, incomplete output prints before the error and exits 1, even with --query. Sort before queries with --sort-by name, monthly-price, or unit-price and --descending. Unknown numeric values sort last in either direction. Default MaxRequests is 500 (range 1..2000). Catalog reads and quotes run serially with a ten-minute child deadline and at least 500 ms between request starts. Quotes reserve no future price or capacity. QuotaGB 0 uses the monthly package minimum. Type is an exact catalog name. Region is a JSON-only storage region override accepting a catalog name or UUID; the global --region still configures vServer. The default for hcm-3 is HCM04. PAYG, egress, and request charges are excluded. Published egress rules conflict, so those costs remain unknown.",
    ],
    handler: Some(Handler::new(&PRICES, |operation, matches, invocation| {
        Box::pin(dispatch::management_with_view(
            invocation,
            operation,
            matches,
            &PRICES,
            execute_prices,
            VIEW,
        ))
    })),
};

fn execute_prices<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Prices,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let result = Client::new(config)
            .list_storage_prices(ctx, input.sdk.clone())
            .await;
        let mut output = dispatch::project_result(result, |mut output| {
            output
                .items
                .sort_by(|left, right| compare(left, right, input));
            output
        });
        if let Err(ExecutionFailure::Sdk(failure)) = &mut output {
            failure.query_partial = true;
        }
        output
    })
}

fn compare(left: &StoragePrice, right: &StoragePrice, input: &Prices) -> Ordering {
    let direction = |order: Ordering| {
        if input.descending {
            order.reverse()
        } else {
            order
        }
    };
    let numeric = |left: Option<f64>, right: Option<f64>| match (left, right) {
        (Some(left), Some(right)) => direction(left.partial_cmp(&right).unwrap_or(Ordering::Equal)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    };
    match input.sort.as_str() {
        "name" => direction(left.type_name.cmp(&right.type_name)),
        "monthly-price" => numeric(left.price.monthly_price, right.price.monthly_price),
        "unit-price" => numeric(left.price_per_gb, right.price_per_gb),
        _ => Ordering::Equal,
    }
}

const VIEW: OutputView = OutputView {
    table: None,
    withhold: None,
    custom: Some(render_prices),
    raw_text: None,
    project_non_json: None,
    transform_query_cells: None,
    use_for_partial: false,
};

fn at<'a>(row: &'a Value, key: &str) -> &'a Value {
    match row {
        Value::Object(fields) => fields.get(key).unwrap_or(&Value::Null),
        _ => &Value::Null,
    }
}

fn array(value: &Value) -> &[Value] {
    match value {
        Value::Array(rows) => rows,
        _ => &[],
    }
}

fn text(value: &Value) -> &str {
    match value {
        Value::String(text) => text,
        _ => "",
    }
}

fn amount(value: &Value) -> Value {
    Value::String(match value {
        Value::Number(value) => output_number::fixed_two(*value),
        _ => "unknown".into(),
    })
}

fn label(value: &Value) -> Value {
    Value::String(if text(value).is_empty() {
        "unknown".into()
    } else {
        escape(text(value))
    })
}

fn render_prices(
    mut stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    output: &render::Projected,
    format: Format,
    query: bool,
) -> Result<bool, render::Error> {
    if format == Format::Json {
        return Ok(false);
    }
    let output = output.for_query()?;
    let metadata = at(&output, "Metadata");
    for note in array(at(metadata, "Notes")) {
        writeln!(
            stderr,
            "{}: {}",
            escape(text(at(note, "Topic"))),
            escape(text(at(note, "Text")))
        )?;
    }
    if at(metadata, "Complete") == &Value::Bool(false) {
        writeln!(stderr, "discovery coverage is incomplete")?;
    }
    if query {
        return Ok(false);
    }
    let items = array(at(&output, "Items"))
        .iter()
        .map(|row| {
            let price = at(row, "Price");
            Value::Object(
                [
                    ("Region", at(row, "Region").clone()),
                    ("Type", at(row, "Type").clone()),
                    ("TypeID", at(row, "TypeID").clone()),
                    ("PurchaseType", at(row, "PurchaseType").clone()),
                    ("PurchaseTypeID", at(row, "PurchaseTypeID").clone()),
                    ("PriceKey", at(row, "PriceKey").clone()),
                    ("QuotaGB", at(row, "QuotaGB").clone()),
                    ("MinQuotaGB", at(row, "MinQuotaGB").clone()),
                    ("MaxQuotaGB", at(row, "MaxQuotaGB").clone()),
                    ("Status", at(price, "Status").clone()),
                    ("Source", at(price, "Source").clone()),
                    ("MonthlyPrice", amount(at(price, "MonthlyPrice"))),
                    ("PricePerGB", amount(at(row, "PricePerGB"))),
                    ("Currency", label(at(price, "Currency"))),
                    ("Tax", label(at(price, "Tax"))),
                ]
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
            )
        })
        .collect();
    match format {
        Format::Table => render::write_table(&mut stdout, &Value::Array(items))?,
        Format::Text => render::write_text(&mut stdout, &Value::Array(items))?,
        Format::Json => return Ok(false),
    }
    Ok(true)
}
