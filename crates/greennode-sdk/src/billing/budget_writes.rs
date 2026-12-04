use super::Client;
use super::envelope::{BudgetData, Envelope};
use super::model::Budget;
use crate::error::SafeText;
use crate::wire::product::{
    evidence::Evidence,
    guard::SourceSet,
    operation::{self, Operation},
    options::Options,
    redirect::{Classification, Retry},
    retry,
};
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext, WriteDispatch};
use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Serialize;
use serde_json::{Map, Value, json};

/// Creates an account-wide budget with a limit in billing credits.
#[derive(Clone)]
pub struct CreateBudgetInput {
    /// Budget name, validated by the API.
    pub name: String,
    /// Billing period, such as `MONTHLY`.
    pub period_type: String,
    /// Budget cost type, such as `ACTUAL`.
    pub r#type: String,
    /// Nonzero limit in billing credits.
    pub limit_amount: i64,
    /// An empty status sends `ACTIVE`.
    pub status: String,
}

crate::error::debug_record!(CreateBudgetInput {
    name,
    period_type,
    r#type,
    limit_amount,
    status
});

impl CreateBudgetInput {
    /// Sets the required fields and uses the default active status.
    pub fn new(
        name: impl Into<String>,
        period_type: impl Into<String>,
        budget_type: impl Into<String>,
        limit_amount: i64,
    ) -> Self {
        Self {
            name: name.into(),
            period_type: period_type.into(),
            r#type: budget_type.into(),
            limit_amount,
            status: String::new(),
        }
    }
}

/// Details returned for a confirmed create.
#[derive(Clone, PartialEq, Serialize)]
pub struct CreateBudgetOutput {
    /// Created budget, including the UUID returned by the API.
    #[serde(rename = "Budget")]
    pub budget: Budget,
}

crate::wire::product::output::public_fields!(CreateBudgetOutput { budget });

/// Changes selected fields on an existing account-wide budget.
#[derive(Clone)]
pub struct UpdateBudgetInput {
    /// Budget UUID, using only ASCII letters, digits, and hyphens.
    pub budget_uuid: String,
    /// Replacement name when set.
    pub name: Option<String>,
    /// Replacement billing period when set.
    pub period_type: Option<String>,
    /// Replacement cost type when set.
    pub r#type: Option<String>,
    /// Replacement limit in billing credits when set.
    pub limit_amount: Option<i64>,
    /// Replacement status, such as `PAUSED`, when set.
    pub status: Option<String>,
}

crate::error::debug_record!(UpdateBudgetInput {
    budget_uuid,
    name,
    period_type,
    r#type,
    limit_amount,
    status
});

impl UpdateBudgetInput {
    /// Selects a budget. Set at least one change before calling the API.
    pub fn new(budget_uuid: impl Into<String>) -> Self {
        Self {
            budget_uuid: budget_uuid.into(),
            name: None,
            period_type: None,
            r#type: None,
            limit_amount: None,
            status: None,
        }
    }
}

/// A confirmed update with no returned budget fields.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct UpdateBudgetOutput {}

crate::wire::product::output::public_fields!(UpdateBudgetOutput {});

/// Selects a budget and its API-managed thresholds for deletion.
#[derive(Clone)]
pub struct DeleteBudgetInput {
    /// Budget UUID, using only ASCII letters, digits, and hyphens.
    pub budget_uuid: String,
}

crate::error::debug_record!(DeleteBudgetInput { budget_uuid });

impl DeleteBudgetInput {
    /// Stores the UUID for validation by [`Client::delete_budget`].
    pub fn new(budget_uuid: impl Into<String>) -> Self {
        Self {
            budget_uuid: budget_uuid.into(),
        }
    }
}

/// A confirmed deletion with no returned budget fields.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct DeleteBudgetOutput {}

crate::wire::product::output::public_fields!(DeleteBudgetOutput {});

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Creates a budget once. Read current state before retrying an unconfirmed create.
    pub async fn create_budget(
        &self,
        ctx: &RequestContext,
        input: CreateBudgetInput,
    ) -> Result<CreateBudgetOutput, Failure<CreateBudgetOutput>> {
        crate::wire::product::exit::finish!("billing.CreateBudget", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; name, period_type, r#type, limit_amount, status);
            if input.name.is_empty()
                || input.period_type.is_empty()
                || input.r#type.is_empty()
                || input.limit_amount == 0
            {
                return Err(not_sent(Error::new(ErrorClass::InvalidInput)));
            }
            let status = if input.status.is_empty() {
                "ACTIVE"
            } else {
                &input.status
            };
            let body = json!({
                "name": input.name,
                "periodType": input.period_type,
                "type": input.r#type,
                "limitAmount": input.limit_amount,
                "status": status,
            });
            let budget = self
                .write(
                    ctx,
                    &write_operation(
                        "billing.CreateBudget",
                        Method::POST,
                        "gateway/api/v1/budgets",
                        false,
                    ),
                    &[],
                    Some(body),
                )
                .await?;
            Ok(CreateBudgetOutput { budget })
        })
    }

    /// Sends only selected fields, once. A request with no changes fails locally.
    pub async fn update_budget(
        &self,
        ctx: &RequestContext,
        input: UpdateBudgetInput,
    ) -> Result<UpdateBudgetOutput, Failure<UpdateBudgetOutput>> {
        crate::wire::product::exit::finish!("billing.UpdateBudget", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; budget_uuid, name, period_type, r#type, limit_amount, status);
            let body: Map<_, _> = [
                ("name", input.name.map(Value::from)),
                ("periodType", input.period_type.map(Value::from)),
                ("type", input.r#type.map(Value::from)),
                ("limitAmount", input.limit_amount.map(Value::from)),
                ("status", input.status.map(Value::from)),
            ]
            .into_iter()
            .filter_map(|(name, value)| value.map(|value| (name.to_owned(), value)))
            .collect();
            if body.is_empty() {
                return Err(not_sent(Error::new(ErrorClass::InvalidInput).with_detail(
                    "vngcloud: invalid input: billing.UpdateBudget requires at least one field to change",
                )));
            }
            self.write::<(), _>(
                ctx,
                &write_operation(
                    "billing.UpdateBudget",
                    Method::PUT,
                    "gateway/api/v1/budgets/{}",
                    true,
                ),
                &[&input.budget_uuid],
                Some(Value::Object(body)),
            )
            .await?;
            Ok(UpdateBudgetOutput {})
        })
    }

    /// Deletes the budget and its API-managed thresholds in one request.
    pub async fn delete_budget(
        &self,
        ctx: &RequestContext,
        input: DeleteBudgetInput,
    ) -> Result<DeleteBudgetOutput, Failure<DeleteBudgetOutput>> {
        crate::wire::product::exit::finish!("billing.DeleteBudget", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; budget_uuid);
            self.write::<(), _>(
                ctx,
                &write_operation(
                    "billing.DeleteBudget",
                    Method::DELETE,
                    "gateway/api/v1/budgets/{}",
                    true,
                ),
                &[&input.budget_uuid],
                None,
            )
            .await?;
            Ok(DeleteBudgetOutput {})
        })
    }

    pub(super) async fn write<T: BudgetData, O>(
        &self,
        ctx: &RequestContext,
        operation: &Operation,
        path: &[&str],
        body: Option<Value>,
    ) -> Result<T, Failure<O>> {
        self.write_with_evidence(ctx, operation, path, body, &mut Evidence::new())
            .await
    }

    pub(super) async fn write_with_evidence<T: BudgetData, O>(
        &self,
        ctx: &RequestContext,
        operation: &Operation,
        path: &[&str],
        body: Option<Value>,
        evidence: &mut Evidence,
    ) -> Result<T, Failure<O>> {
        let session = &self.session;
        let base = session
            .endpoints()
            .billing
            .as_ref()
            .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let body = match body {
            Some(body) => crate::model::sorted_value::to_vec(&body)
                .map(Bytes::from)
                .map_err(|_| not_sent(Error::new(ErrorClass::InvalidInput)))?,
            None => Bytes::new(),
        };
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        let empty = SourceSet::default();
        let options = Options::with_sources(&empty);
        operation::execute_with_evidence::<Envelope<T>>(
            runtime,
            base,
            operation,
            &options,
            path,
            &[],
            session.bearer_source(),
            body,
            evidence,
        )
        .await
        .map(|(_, envelope)| envelope.data)
        .map_err(|failure| {
            let (error, _, dispatch) = failure.into_parts();
            let error = if dispatch == WriteDispatch::MayHaveBeenSent {
                reconcile(operation, error)
            } else {
                error
            };
            Failure::new(error, None, dispatch)
        })
    }
}

pub(super) fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}

fn reconcile(operation: &Operation, error: Error) -> Error {
    let api = error.api_error();
    let status = api.and_then(|api| StatusCode::from_u16(api.observed_status()?).ok());
    let code = api.map_or("", ApiError::code);
    let message = if let Some(status) = status.filter(StatusCode::is_client_error) {
        if !code.is_empty() {
            return error;
        }
        status.canonical_reason().unwrap_or_default()
    } else {
        "budget write outcome is unconfirmed; read current state before retrying"
    };
    let code = if status
        .is_some_and(|status| status.is_redirection() || (status.is_success() && code.is_empty()))
    {
        "InvalidResponse"
    } else {
        code
    };
    Error::from_api(ApiError::new(
        operation.id,
        api.and_then(ApiError::status),
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        false,
    ))
    .with_cause(error)
}

pub(super) fn write_operation(
    id: &'static str,
    method: Method,
    template: &'static str,
    acknowledgement: bool,
) -> Operation {
    Operation {
        id,
        template,
        method,
        class: Classification::Write,
        retry: Retry::Once,
        success: &[StatusCode::OK, StatusCode::CREATED, StatusCode::NO_CONTENT],
        cap: 8 << 20,
        allow_recovery: false,
        allow_empty: acknowledgement,
        no_output: acknowledgement,
        keep_status: true,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: false,
        reflection: crate::wire::product::operation::Reflection::Refuse,
        no_redirect: true,
        report_redirect: true,
        retry_config: retry::Config::default(),
    }
}
