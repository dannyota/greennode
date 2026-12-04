mod pages;

use super::inventory::{get_input, id, list_input, output, page_values, plain, strict};
use super::wire::{ReadGuards, check_path_id, failure, input_error, requires_failure};
use super::{Client, ResponseField};
use crate::model::wire::{Field, WireField, model};
use crate::quote::request::{self, Product, Request, monitor::LOG_QUOTE};
use crate::wire::product::{evidence::Evidence, guard::SourceSet};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, Failure, List, PagedList, RequestContext};
use serde::Serialize;
use serde_json::json;

const GET: super::wire::Read = plain("monitor.GetLogProject", "log-api/v1/projects/{}");
const LIST: super::wire::Read = strict("monitor.ListLogProjects", "log-api/v1/projects");
const CLASSES: super::wire::Read = plain(
    "monitor.ListLogProjectClasses",
    "billing-api/v2/log/quota-class",
);
const QUOTE: super::wire::Read = plain(LOG_QUOTE, "billing-api/v2/log/prices/created-price");
const PAGE: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "content",
        shape: Shape::Array(&Shape::Any),
    },
    ShapeField {
        name: "currentPage",
        shape: Shape::Any,
    },
    ShapeField {
        name: "pageSize",
        shape: Shape::Any,
    },
    ShapeField {
        name: "totalPages",
        shape: Shape::Any,
    },
    ShapeField {
        name: "totalElements",
        shape: Shape::Any,
    },
]);
const GUARDED_PAGE: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "content",
        shape: Shape::Array(&PROJECT_GUARD),
    },
    ShapeField {
        name: "currentPage",
        shape: Shape::Any,
    },
    ShapeField {
        name: "pageSize",
        shape: Shape::Any,
    },
    ShapeField {
        name: "totalPages",
        shape: Shape::Any,
    },
    ShapeField {
        name: "totalElements",
        shape: Shape::Any,
    },
]);
const PROJECT_GUARD: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "id",
        shape: Shape::Any,
    },
    ShapeField {
        name: "name",
        shape: Shape::Any,
    },
    ShapeField {
        name: "description",
        shape: Shape::Any,
    },
    ShapeField {
        name: "status",
        shape: Shape::Any,
    },
    ShapeField {
        name: "billingStatus",
        shape: Shape::Any,
    },
    ShapeField {
        name: "projectType",
        shape: Shape::Any,
    },
    ShapeField {
        name: "createdAt",
        shape: Shape::Any,
    },
]);
const RETENTION_GUARD: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "amount",
        shape: Shape::Any,
    },
    ShapeField {
        name: "minSize",
        shape: Shape::Any,
    },
    ShapeField {
        name: "maxSize",
        shape: Shape::Any,
    },
    ShapeField {
        name: "step",
        shape: Shape::Any,
    },
    ShapeField {
        name: "packageId",
        shape: Shape::Any,
    },
]);
const CLASS_GUARD: Shape<'static> = Shape::Array(&Shape::Object(&[
    ShapeField {
        name: "id",
        shape: Shape::Any,
    },
    ShapeField {
        name: "name",
        shape: Shape::Any,
    },
    ShapeField {
        name: "description",
        shape: Shape::Any,
    },
    ShapeField {
        name: "priority",
        shape: Shape::Any,
    },
    ShapeField {
        name: "status",
        shape: Shape::Any,
    },
    ShapeField {
        name: "config",
        shape: Shape::Object(&[ShapeField {
            name: "retentions",
            shape: Shape::Array(&RETENTION_GUARD),
        }]),
    },
]));
get_input!(
    /// Selects a log project.
    GetLogProjectInput,
    /// Log project identifier.
    log_project_id
);
list_input!(
    /// Selects all log class offerings.
    ListLogProjectClassesInput
);
/// Filters and pagination for log projects.
#[derive(Clone, Default)]
pub struct ListLogProjectsInput {
    /// Name filter.
    pub query: String,
    /// Billing status filter.
    pub billing_status: String,
    /// Zero-based page.
    pub page: i64,
    /// Requested page size. Non-positive values select 100.
    pub size: i64,
}
crate::error::debug_record!(ListLogProjectsInput {
    query,
    billing_status,
    page,
    size
});

/// One page of log projects.
pub type ListLogProjectsOutput = PagedList<LogProject>;
/// Available log project classes.
pub type ListLogProjectClassesOutput = List<LogProjectClass>;
/// A selected log project.
#[derive(Clone, Serialize)]
pub struct GetLogProjectOutput {
    /// The selected project.
    #[serde(rename = "LogProject")]
    pub log_project: LogProject,
}

crate::wire::product::output::public_fields!(GetLogProjectOutput { log_project });

model! { @ true;
    /// Log project inventory item.
    pub struct LogProject {
        /// Log project identifier.
        id:String=>"id","ID";
        /// Project name.
        project_name:String=>"name","ProjectName";
        /// Project description.
        project_description:String=>"description","ProjectDescription";
        /// Current provisioning status.
        status:String=>"status","Status";
        /// Current billing status.
        billing_status:String=>"billingStatus","BillingStatus";
        /// Provider project type.
        project_type:String=>"projectType","ProjectType";
        /// Provider creation timestamp text.
        created_at:String=>"createdAt","CreatedAt";
    }
}
model! { @ true;
    /// Retention option in a log project class.
    pub struct LogProjectRetention {
        /// Retention window in days.
        amount:ResponseField<i64> =>"amount","Amount";
        /// Minimum GB per day.
        min_size:ResponseField<i64> =>"minSize","MinSize";
        /// Maximum GB per day.
        max_size:ResponseField<i64> =>"maxSize","MaxSize";
        /// GB per day increment.
        step:ResponseField<i64> =>"step","Step";
        /// Billing package identifier.
        package_id:String=>"packageId","PackageID";
    }
}
model! { @ true; struct Retentions { items:Vec<LogProjectRetention> =>"retentions","Retentions"; } }
model! { @ true; struct ClassWire {
    id:String=>"id","ID"; name:String=>"name","Name"; description:String=>"description","Description";
    priority:ResponseField<i64> =>"priority","Priority"; status:String=>"status","Status"; config:Retentions=>"config","Config";
} }
/// Log project class and its retention offerings.
#[derive(Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct LogProjectClass {
    /// Class identifier.
    #[serde(rename = "ID")]
    pub id: String,
    /// Class name.
    pub name: String,
    /// Class description.
    pub description: String,
    /// Display priority.
    pub priority: ResponseField<i64>,
    /// Class availability.
    pub status: String,
    /// Retention offerings in this class.
    pub retentions: Vec<LogProjectRetention>,
}
crate::wire::product::output::public_fields!(LogProjectClass {
    id,
    name,
    description,
    priority,
    status,
    retentions
});

model! { @ private; @ true; struct ProjectPage {
    items:Option<Vec<LogProject>> =>"content","Items"; page:Option<i64> =>"currentPage","Page"; size:Option<i64> =>"pageSize","PageSize";
    total:Option<i64> =>"totalElements","TotalItem"; pages:Option<i64> =>"totalPages","TotalPage";
}}

/// Selects the log project to price.
#[derive(Clone)]
pub struct CreateLogProjectInput {
    /// Project name.
    pub name: String,
    /// Project description.
    pub description: String,
    /// Class name. Empty selects Basic.
    pub class: String,
    /// Retention period. Zero selects the only option when unique.
    pub retention_days: i64,
    /// GB per day. Zero selects the minimum.
    pub gb_per_day: i64,
    /// Price guard for orders. The quote ignores it.
    pub max_price: f64,
    /// Settlement control for orders. The quote ignores it.
    pub no_wait: bool,
}
crate::error::debug_record!(CreateLogProjectInput {
    name,
    description,
    class,
    retention_days,
    gb_per_day,
    max_price,
    no_wait
});

impl CreateLogProjectInput {
    /// Selects the project name to price.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            class: String::new(),
            retention_days: 0,
            gb_per_day: 0,
            max_price: 0.0,
            no_wait: false,
        }
    }
}
model! { @ true;
    /// Price to create a log project, in VND.
    pub struct QuoteCreateLogProjectOutput {
        /// Price after discounts.
        optimum_price:ResponseField<f64> =>"optimumPrice","OptimumPrice";
        /// Base price.
        original_price:ResponseField<f64> =>"originalPrice","OriginalPrice";
        /// Discount amount.
        discount_price:ResponseField<f64> =>"discountPrice","DiscountPrice";
        /// Discount percentage, when reported.
        discount_percent:Option<ResponseField<f64>> =>"discountPercent","DiscountPercent";
        /// Components of the price.
        properties:Vec<LogProjectPriceProperty> =>"propertiesPrice","Properties";
    }
}
model! { @ true;
    /// Price component of a log project quote.
    pub struct LogProjectPriceProperty {
        /// Component name.
        name:String=>"name","Name";
        /// Component description, when reported.
        description:Option<String> =>"description","Description";
        /// Discounted amount.
        optimum_price:ResponseField<f64> =>"optimumPrice","OptimumPrice";
        /// Base amount.
        original_price:ResponseField<f64> =>"originalPrice","OriginalPrice";
        /// Discount amount.
        discount_price:ResponseField<f64> =>"discountPrice","DiscountPrice";
        /// Discount percentage, when reported.
        discount_percent:Option<ResponseField<f64>> =>"discountPercent","DiscountPercent";
    }
}

fn quote_input(message: String, evidence: &Evidence) -> Error {
    let mut message = format!("vngcloud: invalid input: {message}");
    if evidence.text_reflects(&message) {
        message = "vngcloud: invalid input: log quote rejected".into();
    }
    if evidence.text_reflects(&message) {
        Error::new(crate::ErrorClass::InvalidInput)
    } else {
        input_error(message)
    }
}

impl Client {
    /// Reads a log project by identifier.
    pub async fn get_log_project(
        &self,
        ctx: &RequestContext,
        input: GetLogProjectInput,
    ) -> Result<GetLogProjectOutput, Failure<GetLogProjectOutput>> {
        crate::wire::product::exit::finish!("monitor.GetLogProject", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            super::credit_inputs(&[&input.log_project_id]);
            check_path_id(GET.id, "LogProjectID", &input.log_project_id)?;
            let mut evidence = Evidence::new();
            self.read_projected(ctx, &GET, &[&input.log_project_id], &[], &mut evidence, |raw, evidence| {
                let mut log_project = output::<Field<LogProject>>(&raw, &Shape::Any, &GET, evidence)?.0;
                if !id(&mut log_project.id, evidence) || !log_project.redact(evidence) {
                    return Err(GET.invalid(evidence));
                }
                Ok(GetLogProjectOutput { log_project })
            }).await.map_err(failure)
        }; monitor)
    }
    /// Lists one page of log projects.
    pub async fn list_log_projects(
        &self,
        ctx: &RequestContext,
        input: ListLogProjectsInput,
    ) -> Result<ListLogProjectsOutput, Failure<ListLogProjectsOutput>> {
        crate::wire::product::exit::finish!("monitor.ListLogProjects", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListLogProjectsInput; query, billing_status, page, size);
            super::credit_inputs(&[&input.query, &input.billing_status]);
            let mut evidence = Evidence::new();
            let (page, size) = page_values(input.page, input.size, 0, 100);
            let mut query = vec![("page", page.as_str()), ("size", size.as_str())];
            if !input.query.is_empty() {
                query.push(("query", &input.query));
            }
            if !input.billing_status.is_empty() {
                query.push(("billing_status", &input.billing_status));
            }
            self.read_projected(ctx, &LIST, &[], &query, &mut evidence, |raw, evidence| {
            let wire = output::<Option<ProjectPage>>(&raw, &PAGE, &LIST, evidence)?
                .unwrap_or_default();
            let ProjectPage {
                items: Some(mut items),
                page: Some(mut page),
                size: Some(mut page_size),
                total: Some(mut total_item),
                pages: Some(mut total_page),
            } = wire
            else {
                return Err(LIST.error(
                    Some(200),
                    "InvalidResponse",
                    "name search was incomplete or ambiguous",
                    false,
                    evidence,
                ));
            };
            if !items
                .iter_mut()
                .all(|item| id(&mut item.id, evidence) && item.redact(evidence))
                || ![&mut page, &mut page_size, &mut total_item, &mut total_page]
                    .into_iter()
                    .all(|n| n.redact(evidence))
            {
                return Err(LIST.invalid(evidence));
            }
            Ok(PagedList {
                items,
                page,
                page_size,
                total_item,
                total_page,
            })
            }).await.map_err(failure)
        }; monitor)
    }
    /// Lists classes and retention options for log projects.
    pub async fn list_log_project_classes(
        &self,
        ctx: &RequestContext,
        _: ListLogProjectClassesInput,
    ) -> Result<ListLogProjectClassesOutput, Failure<ListLogProjectClassesOutput>> {
        crate::wire::product::exit::finish!("monitor.ListLogProjectClasses", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let mut evidence = Evidence::new();
            let mut classes = self
                .log_classes(ctx, CLASSES.id, &mut evidence)
                .await
                .map_err(failure)?;
            if !classes.iter_mut().all(|class| {
                id(&mut class.id, &evidence)
                    && [&mut class.name, &mut class.description, &mut class.status]
                        .into_iter()
                        .all(|text| text.redact(&evidence))
                    && class.priority.redact(&evidence)
                    && class.config.items.iter_mut().all(|option| {
                        id(&mut option.package_id, &evidence) && option.redact(&evidence)
                    })
            }) {
                return Err(failure(CLASSES.invalid(&evidence)));
            }
            Ok(List {
                items: classes
                    .into_iter()
                    .map(|class| LogProjectClass {
                        id: class.id,
                        name: class.name,
                        description: class.description,
                        priority: class.priority,
                        status: class.status,
                        retentions: class.config.items,
                    })
                    .collect(),
            })
        }; monitor)
    }
    /// Quotes the cost to create a log project.
    pub async fn quote_create_log_project(
        &self,
        ctx: &RequestContext,
        input: CreateLogProjectInput,
    ) -> Result<QuoteCreateLogProjectOutput, Failure<QuoteCreateLogProjectOutput>> {
        crate::wire::product::exit::finish!("monitor.QuoteCreateLogProject", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; name, description, class, retention_days, gb_per_day, max_price, no_wait);
            super::credit_inputs(&[&input.name, &input.description, &input.class]);
            if input.name.is_empty() {
                return Err(requires_failure(LOG_QUOTE, "Name"));
            }
            self.log_quote(ctx, input).await.map_err(failure)
        }; monitor)
    }
    async fn log_classes(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        evidence: &mut Evidence,
    ) -> Result<Vec<ClassWire>, Error> {
        let read = super::wire::Read { id: op, ..CLASSES };
        self.read_projected(ctx, &read, &[], &[], evidence, |raw, evidence| {
            if op == LOG_QUOTE || evidence.guards_reads() {
                return Ok(super::wire::decode_typed::<Field<Vec<ClassWire>>>(
                    &raw,
                    &CLASS_GUARD,
                    &read,
                    evidence,
                )?
                .0);
            }
            Ok(output::<Field<Vec<ClassWire>>>(&raw, &Shape::Any, &read, evidence)?.0)
        })
        .await
    }
    async fn log_quote(
        &self,
        ctx: &RequestContext,
        input: CreateLogProjectInput,
    ) -> Result<QuoteCreateLogProjectOutput, Error> {
        let mut evidence = Evidence::new();
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| *error)?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        if [&input.name, &input.description, &input.class]
            .into_iter()
            .any(|text| evidence.text_reflects(text))
        {
            return Err(quote_input(
                format!("{LOG_QUOTE} requires a safe Name, Description, and Class"),
                &evidence,
            ));
        }
        let terms = self
            .prepare_log_order(ctx, LOG_QUOTE, &input, &mut evidence, SourceSet::default())
            .await?;
        let (quote, _) = self
            .price_log_order(ctx, LOG_QUOTE, &terms, &mut evidence)
            .await?;
        crate::wire::product::guard::decide_with_sources(&evidence, &terms.sources, |_| quote)
            .map_err(|error| *error)
    }

    pub(super) async fn prepare_log_order(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        input: &CreateLogProjectInput,
        evidence: &mut Evidence,
        mut sources: SourceSet,
    ) -> Result<LogOrder, Error> {
        let read = super::wire::Read { id: op, ..QUOTE };
        let catalogue = super::wire::Read { id: op, ..CLASSES };
        let (classes, proof) = self
            .read_source(
                ctx,
                &catalogue,
                (&[], &[]),
                evidence,
                ReadGuards {
                    sources: Some(&sources),
                    ..ReadGuards::default()
                },
                |raw, evidence| {
                    super::wire::decode_typed::<Field<Vec<ClassWire>>>(
                        &raw,
                        &CLASS_GUARD,
                        &catalogue,
                        evidence,
                    )
                    .map(|classes| classes.0)
                },
            )
            .await?;
        sources.extend(&proof);
        let name = if input.class.is_empty() {
            "Basic"
        } else {
            &input.class
        };
        if evidence.text_reflects(name) {
            return Err(read.invalid(evidence));
        }
        let class = classes
            .iter()
            .find(|class| class.name == name)
            .filter(|class| class.status == "ACTIVE" && !class.config.items.is_empty())
            .ok_or_else(|| {
                quote_input(format!("{op} requires Class an orderable class"), evidence)
            })?;
        let options = &class.config.items;
        let retention = if input.retention_days == 0 {
            let [only] = options.as_slice() else {
                return Err(quote_input(
                    format!("{op} requires RetentionDays an available retention option"),
                    evidence,
                ));
            };
            only
        } else {
            options
                .iter()
                .find(|option| option.amount == ResponseField::Value(input.retention_days))
                .ok_or_else(|| {
                    quote_input(
                        format!("{op} requires RetentionDays an available retention option"),
                        evidence,
                    )
                })?
        };
        let (ResponseField::Value(days), ResponseField::Value(minimum)) =
            (retention.amount, retention.min_size)
        else {
            return Err(read.invalid(evidence));
        };
        let quantity = if input.gb_per_day == 0 {
            minimum
        } else {
            input.gb_per_day
        }
        .checked_mul(days)
        .ok_or_else(|| {
            quote_input(
                format!("{op} GBPerDay and RetentionDays produce an overflowing quantity"),
                evidence,
            )
        })?;
        let ids = [retention.package_id.as_str()];
        if ids.iter().any(|id| evidence.id_reflects(id)) {
            return Err(read.invalid(evidence));
        }
        let body = json!({"redirectUrl":"https://vmonitor.console.vngcloud.vn/quota-usages/log","packageId":retention.package_id,"quantity":quantity,"buyWith":{},"monthPeriod":1,"projectName":input.name,"projectDescription":input.description,"pay":true});
        Ok(LogOrder {
            sources,
            cap: input.max_price,
            body,
            class_id: class.id.clone(),
            package_id: retention.package_id.clone(),
        })
    }

    pub(super) async fn price_log_order(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        terms: &LogOrder,
        evidence: &mut Evidence,
    ) -> Result<(QuoteCreateLogProjectOutput, SourceSet), Error> {
        let read = super::wire::Read { id: op, ..QUOTE };
        let ids = [terms.class_id.as_str(), terms.package_id.as_str()];
        let req = Request {
            operation: op,
            template: QUOTE.route,
            product: Product::Monitor {
                identifiers: &ids,
                no_redirect: false,
            },
            path: &[],
            query: &[],
            body: Some(&terms.body),
        };
        let (raw, proof) = if op == LOG_QUOTE {
            let raw =
                request::exchange_with_sources(&self.session, ctx, evidence, req, &terms.sources)
                    .await
                    .map_err(|error| *error)?;
            (raw, SourceSet::default())
        } else {
            let (raw, proof) = request::monitor::exchange_order_price(
                &self.session,
                ctx,
                evidence,
                req,
                (&terms.sources, 0.0, terms.cap),
            )
            .await
            .map_err(|error| *error)?;
            (request::Projection::new(raw, None), proof)
        };
        let quote = raw
            .decode(|raw| {
                let mut quote: QuoteCreateLogProjectOutput =
                    output(raw, &Shape::Any, &read, evidence).map_err(Box::new)?;
                if ids.iter().any(|id| evidence.id_reflects(id)) || !quote.redact(evidence) {
                    return Err(Box::new(read.invalid(evidence)));
                }
                Ok(quote)
            })
            .map_err(|error| *error)?;
        Ok((quote, proof))
    }
}

pub(super) struct LogOrder {
    pub(super) sources: SourceSet,
    cap: f64,
    pub(super) body: serde_json::Value,
    pub(super) class_id: String,
    pub(super) package_id: String,
}
