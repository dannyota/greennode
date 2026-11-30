use super::*;
use crate::cli::dispatch::{Format, OutputView};
use crate::cli::input::JsonSetter;
use crate::cli::render::{self, Value};
use greennode_sdk::storage::{GetProjectAutoRenewInput, PutProjectAutoRenewInput};

const PERIOD: Field = field("period-months", "*int", false);
const ENABLED: Field = field("enabled", "*bool", true);
const MAX_PRICE: Field = field("max-price", "float64", false);
const RENEW_REGION_NOTE: &str = "`Region` is a vStorage region name, set through `--cli-input-json`. With no `Region`, `hcm-3` maps to `HCM04` and `han-1` maps to `HAN02`.";

macro_rules! renewal_input {
    ($defaults:expr $(, $extra:expr)*) => {
        InputDescriptor {
            project_binding: Some(("ProjectID", |input, value| input.project_id = value.into())),
            ..descriptor($defaults, &[
                region!(),
                InputField {
                    json_name: "ProjectID",
                    flag: None,
                    secret: false,
                    nullable: false,
                    set_json: JsonSetter::Value(|input, value| {
                        input.project_id = value.as_str().ok_or(())?.into();
                        Ok(())
                    }),
                    set_flag: None,
                    requirement: Requirement::Nonzero(|input| !input.project_id.is_empty()),
                },
                InputField {
                    json_name: "PeriodMonths",
                    flag: Some(PERIOD),
                    secret: false,
                    nullable: false,
                    set_json: JsonSetter::Value(|input, value| {
                        input.period_months = Some(value.as_i64().ok_or(())?);
                        Ok(())
                    }),
                    set_flag: Some(|input, flags| {
                        input.period_months = flags.get_one::<i64>(PERIOD.name).copied();
                        Ok(())
                    }),
                    requirement: Requirement::Optional,
                },
                $($extra,)*
            ])
        }
    };
}

const GET_INPUT: InputDescriptor<GetProjectAutoRenewInput> =
    renewal_input!(|| GetProjectAutoRenewInput::new(""));
const PUT_INPUT: InputDescriptor<PutProjectAutoRenewInput> = InputDescriptor {
    guard: Some(|input, _| {
        input.enabled.map(|_| ()).ok_or(InputError(
            "--enabled=true or --enabled=false is required; JSON Enabled must be non-null",
        ))
    }),
    ..renewal_input!(
        || PutProjectAutoRenewInput {
            enabled: None,
            ..PutProjectAutoRenewInput::new("", false)
        },
        InputField {
            json_name: "Enabled",
            flag: Some(ENABLED),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.enabled = Some(value.as_bool().ok_or(())?);
                Ok(())
            }),
            set_flag: Some(|input, flags| {
                input.enabled = flags.get_one::<bool>(ENABLED.name).copied();
                Ok(())
            }),
            requirement: Requirement::Presence,
        },
        InputField {
            json_name: "MaxPrice",
            flag: Some(MAX_PRICE),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.max_price = value.as_f64().ok_or(())?;
                Ok(())
            }),
            set_flag: Some(|input, flags| {
                input.max_price = *flags.get_one::<f64>(MAX_PRICE.name).ok_or(())?;
                Ok(())
            }),
            requirement: Requirement::Optional,
        }
    )
};

macro_rules! renewal_operation {
    ($name:literal, $sdk:literal, $help:literal, $kind:ident, $method:ident, $input:ident, $flags:expr, $notes:expr, $example:literal, $project:expr) => {
        Operation {
            name: $name,
            sdk_operation: $sdk,
            short_help: $help,
            example: Some($example),
            presence_required_fields: &[],
            inherited_bindings: &[PROJECT],
            kind: Kind::$kind,
            flags: $flags,
            json_fields: &[REGION],
            extra_flags: &[],
            notes: $notes,
            handler: Some(Handler::new(&$input, |operation, matches, invocation| {
                let view = OutputView {
                    custom: Some(renewal_table),
                    use_for_partial: matches
                        .get_one::<String>("query")
                        .is_none_or(String::is_empty),
                    ..OutputView::default()
                };
                Box::pin(dispatch::management_with_view(
                    invocation,
                    operation,
                    matches,
                    &$input,
                    |ctx, config, input| {
                        Box::pin(async move {
                            ($project)(Client::new(config).$method(ctx, input.clone()).await)
                        })
                    },
                    view,
                ))
            })),
        }
    };
}

pub(super) const GET: Operation = renewal_operation!(
    "get-project-auto-renew",
    "storage.GetProjectAutoRenew",
    "Get project auto-renew",
    Read,
    get_project_auto_renew,
    GET_INPUT,
    &[PERIOD],
    &[
        RENEW_REGION_NOTE,
        "Reads joined project and billing renewal state. `--period-months` previews 1, 3, 6, or 12 months. The estimate uses today's monthly create quote and includes VAT. Pricing failure returns null prices and `PriceStatus` Unavailable."
    ],
    "greennode storage get-project-auto-renew --region hcm-3 --project-id project-1",
    get_output
);

pub(super) const PUT: Operation = renewal_operation!(
    "put-project-auto-renew",
    "storage.PutProjectAutoRenew",
    "Put project auto-renew",
    Write,
    put_project_auto_renew,
    PUT_INPUT,
    &[ENABLED, PERIOD, MAX_PRICE],
    &[
        RENEW_REGION_NOTE,
        "Requires `--enabled=true` or `--enabled=false`, or a non-null JSON `Enabled`. Enabling authorizes repeated future charges until disabled. `--period-months` accepts 1, 3, 6, or 12. Omission selects one month when off or keeps the configured period when on.",
        "`--max-price` checks today's estimated renewal charge: monthly quote times months, VAT included. The cap is required for enable and period changes; an unchanged setting needs no new cap. The cap applies only to this request. Disable needs no price or quote; omit `--period-months` when disabling. Disable does not cancel a charge already in progress.",
        "Sends one PUT without `--yes` or a prompt. A read-only profile refuses before any request. On `NotSettled`, read the state and reconcile both inventories before changing it again. Another actor can change the setting after confirmation."
    ],
    "greennode storage put-project-auto-renew --region hcm-3 --project-id project-1 --enabled=true --period-months 1 --max-price 30000",
    put_output
);

#[expect(
    clippy::result_large_err,
    reason = "CLI failures carry SDK diagnostics and partial output"
)]
fn get_output(
    result: Result<
        greennode_sdk::storage::GetProjectAutoRenewOutput,
        greennode_sdk::Failure<greennode_sdk::storage::GetProjectAutoRenewOutput>,
    >,
) -> dispatch::ExecutionResult {
    match result {
        Ok(output) => Ok(Some(render::project(&output))),
        Err(failure) => Err(without_partial(failure)),
    }
}

#[expect(
    clippy::result_large_err,
    reason = "CLI failures carry SDK diagnostics and partial output"
)]
fn put_output(
    result: Result<
        greennode_sdk::storage::PutProjectAutoRenewOutput,
        greennode_sdk::Failure<greennode_sdk::storage::PutProjectAutoRenewOutput>,
    >,
) -> dispatch::ExecutionResult {
    match result {
        Err(failure)
            if !failure
                .error()
                .has_class(greennode_sdk::ErrorClass::NotSettled) =>
        {
            Err(without_partial(failure))
        }
        result => dispatch::project_result(result, std::convert::identity),
    }
}

fn without_partial<T>(failure: greennode_sdk::Failure<T>) -> dispatch::ExecutionFailure {
    let (error, _, dispatch) = failure.into_parts();
    dispatch::OperationFailure {
        error,
        partial: None,
        dispatch,
        query_partial: false,
    }
    .into()
}

fn renewal_table(
    writer: &mut dyn std::io::Write,
    _: &mut dyn std::io::Write,
    projected: &render::Projected,
    format: Format,
    queried: bool,
) -> Result<bool, render::Error> {
    if format != Format::Table || queried {
        return Ok(false);
    }
    let Value::Object(mut output) = projected.for_query()? else {
        return Ok(false);
    };
    let mut row = match output.remove("State") {
        Some(Value::Object(row)) => row,
        Some(Value::Null) => {
            render::write_table(&mut { writer }, &Value::Null)?;
            return Ok(true);
        }
        _ => return Ok(false),
    };
    row.remove("EndBillingTime");
    row.remove("MonthlyPrice");
    if let Some(Value::String(time)) = row.get_mut("EndTime")
        && let Some((whole, _)) = time.split_once('.')
    {
        *time = format!("{whole}Z");
    }
    let disabled = row.get("Enabled") == Some(&Value::Bool(false));
    for key in ["QuotedRenewalCharge", "NextCharge"] {
        if let Some(value) = row.get_mut(key)
            && *value == Value::Null
        {
            *value = Value::String(
                if key == "NextCharge" && disabled {
                    "none scheduled"
                } else {
                    "unavailable"
                }
                .into(),
            );
        }
    }
    if let Some(changed) = output.remove("Changed") {
        row.insert("Changed".into(), changed);
    }
    render::write_table(&mut { writer }, &Value::Object(row))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewal_table_renders_nil_state_like_go() {
        let projected = render::project(&greennode_sdk::storage::PutProjectAutoRenewOutput {
            state: None,
            changed: false,
        })
        .unwrap();
        let mut table = Vec::new();
        assert!(
            renewal_table(
                &mut table,
                &mut Vec::new(),
                &projected,
                Format::Table,
                false
            )
            .unwrap()
        );
        assert!(
            table
                == include_bytes!(
                    "../../../tests/fixtures/storage/project-auto-renew-null-state.table.golden"
                ),
            "renewal table with null state differs from Go"
        );
    }
}
