use std::collections::HashSet;
use std::time::Duration;

use http::{Method, StatusCode};
use serde::Serialize;
use serde_json::json;

use crate::billing_resources::{self, AutoRenewInfo, RenewPeriod, RenewalRejection, Setting};
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, guarded_poll},
    options::Options,
};
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};

use super::mutations::{
    Destination, Mutation, check_context, input_error, not_sent, tick, typed_error,
};
use super::nat_catalog::NatScope;
use super::nat_quote::{self, nat_purchase_body};
use super::nat_writes::{definite_refusal, invalid, nat_ack, nat_error, nat_failure};
use super::wire::{Read, Style, bind_source, check_sources};
use super::{Client, NatInstance, QuoteCreateNatInstanceInput};

const OP: &str = "network.CreateNATInstance";
const ROUTE: &str = "vnetwork/v1/{}/{}/nats";
const READ: Read = Read::new(OP, ROUTE, Style::NatCatalog);
const ORDER: Mutation = Mutation::new(OP, ROUTE, Method::POST, &[StatusCode::CREATED])
    .protected(false, "NAT response withheld");
const ORDER_WAIT: Duration = Duration::from_secs(900);
const PROVISIONING_INTERVAL: Duration = Duration::from_secs(5);
const RENEWAL_WAIT: Duration = Duration::from_secs(30);
const RENEWAL_INTERVAL: Duration = Duration::from_secs(2);

/// Selects the NAT name, placement, package, and purchase price cap.
pub type CreateNatInstanceInput = QuoteCreateNatInstanceInput;

/// The observed NAT, quote, and billing renewal state.
#[derive(Clone, PartialEq, Serialize)]
pub struct CreateNatInstanceOutput {
    /// The observed NAT, when known.
    #[serde(rename = "NATInstance")]
    pub nat_instance: Option<NatInstance>,
    /// Order identifier when returned by the provider.
    #[serde(rename = "OrderID")]
    pub order_id: String,
    /// Quoted monthly amount.
    #[serde(rename = "MonthlyPrice")]
    pub monthly_price: f64,
    /// Quoted order total.
    #[serde(rename = "TotalPrice")]
    pub total_price: f64,
    /// Quote currency.
    #[serde(rename = "Currency")]
    pub currency: String,
    /// Last confirmed billing renewal state.
    #[serde(rename = "AutoRenew")]
    pub auto_renew: Option<bool>,
}

crate::wire::product::output::public_fields!(CreateNatInstanceOutput {
    nat_instance,
    order_id,
    monthly_price,
    total_price,
    currency,
    auto_renew
});

struct Purchase {
    scope: NatScope,
    sku: String,
    baseline: HashSet<String>,
}

struct BillingState {
    channel: i64,
    auto_renew: bool,
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl Client {
    /// Purchases a NAT and waits for the billing resource to confirm renewal is off.
    pub async fn create_nat_instance(
        &self,
        ctx: &RequestContext,
        input: CreateNatInstanceInput,
    ) -> Result<CreateNatInstanceOutput, Failure<CreateNatInstanceOutput>> {
        crate::wire::product::exit::finish!("network.CreateNATInstance", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; name, zone_id, availability_zone_id, package_id, vpc_id, max_price);
            let mut evidence = self
                .request_evidence_from(ctx, Evidence::for_write())
                .map_err(not_sent)?;
            self.nat_write_auth(OP, &evidence).map_err(not_sent)?;
            nat_quote::check_input(&input, &evidence)
                .map_err(|error| not_sent(nat_error(OP, error, &evidence)))?;
            let mut purchase = self
                .nat_purchase(ctx, &input, &mut evidence)
                .await
                .map_err(|error| not_sent(nat_error(OP, error, &evidence)))?;
            let quote = self
                .nat_purchase_price(ctx, &mut purchase.scope, &input, OP, &mut evidence)
                .await
                .map_err(|error| {
                    not_sent(if error.has_class(ErrorClass::PriceAboveMax) {
                        error
                    } else {
                        nat_error(OP, error, &evidence)
                    })
                })?;

            let mut output = CreateNatInstanceOutput {
                nat_instance: None,
                order_id: String::new(),
                monthly_price: quote.monthly_price,
                total_price: quote.total_price,
                currency: quote.currency,
                auto_renew: None,
            };
            let scope = &purchase.scope;
            let mut body = nat_purchase_body(scope, &input);
            body["tagDetails"] = json!([]);
            let clock = self.session.clock();
            let order_ctx = ctx.child_with_deadline(clock.monotonic_now() + ORDER_WAIT);
            let order = self
                .mutate::<CreateNatInstanceOutput>(
                    &order_ctx,
                    &ORDER,
                    Destination {
                        base: &scope.base,
                        path: &[&scope.zone, &scope.project],
                        options: Options::with_sources(&scope.sources),
                    },
                    Some(&body),
                    &mut evidence,
                )
                .await;
            let order_error = match order {
                Ok(reply) => bind_source(
                    &reply,
                    &evidence,
                    || invalid(OP, &evidence),
                    |body| nat_ack(OP, body, &evidence),
                )
                .and_then(|proof| {
                    purchase
                        .scope
                        .sources
                        .extend(proof.sources().map_err(|error| *error)?);
                    Ok(())
                })
                .err(),
                Err(failure) if failure.write_dispatch() == WriteDispatch::NotSent => {
                    return Err(failure);
                }
                Err(failure) => Some(failure.into_parts().0),
            };
            let wait = ctx.child_with_deadline(clock.monotonic_now() + ORDER_WAIT);
            let mut first_poll_sources = purchase.scope.sources.clone();
            if order_error.as_ref().is_some_and(definite_refusal) {
                let observed = self
                    .nat_write_inventory(
                        &wait,
                        &purchase.scope,
                        READ,
                        &purchase.scope.sources,
                        &mut evidence,
                    )
                    .await
                    .and_then(|(rows, sources)| {
                        check_sources(&evidence, &sources)?;
                        check_context(&wait, clock)?;
                        let found = rows.iter().any(|row| {
                            row.nat_name == input.name && !purchase.baseline.contains(&row.uuid)
                        });
                        Ok((found, sources))
                    });
                match observed {
                    Ok((false, _)) => {
                        if let Some(error) = order_error {
                            return Err(Failure::new(
                                error,
                                Some(output),
                                WriteDispatch::MayHaveBeenSent,
                            ));
                        }
                    }
                    Ok((true, sources)) => first_poll_sources.extend(&sources),
                    Err(error) => {
                        return Err(nat_failure(OP, order_error, Some(error), output, &evidence));
                    }
                }
            }
            match self
                .wait_nat_order(
                    &wait,
                    &purchase,
                    &input,
                    &mut output,
                    (order_error.is_none(), first_poll_sources),
                    &mut evidence,
                )
                .await
            {
                Ok(()) => Ok(output),
                Err(error) if error.has_class(ErrorClass::Failed) => Err(Failure::new(
                    error,
                    Some(output),
                    WriteDispatch::MayHaveBeenSent,
                )),
                Err(error) => Err(nat_failure(OP, order_error, Some(error), output, &evidence)),
            }
        })
    }

    async fn nat_purchase(
        &self,
        ctx: &RequestContext,
        input: &CreateNatInstanceInput,
        evidence: &mut Evidence,
    ) -> Result<Purchase, Error> {
        let mut scope = self
            .nat_scope(ctx, READ, input.zone_id.clone(), evidence, false)
            .await?;
        let offer = self
            .check_nat_placement(ctx, &mut scope, input, OP, evidence)
            .await?;
        let (rows, inventory) = self
            .nat_write_inventory(ctx, &scope, READ, &scope.sources, evidence)
            .await?;
        scope.sources.extend(&inventory);
        if rows
            .iter()
            .any(|row| row.nat_name == input.name || row.vpc.uuid == input.vpc_id)
        {
            return Err(input_error(OP, ": NAT name or VPC already has a NAT"));
        }
        Ok(Purchase {
            scope,
            sku: offer.billing_sku,
            baseline: rows.into_iter().map(|row| row.uuid).collect(),
        })
    }

    async fn wait_nat_order(
        &self,
        ctx: &RequestContext,
        purchase: &Purchase,
        input: &CreateNatInstanceInput,
        output: &mut CreateNatInstanceOutput,
        (accepted, mut sources): (bool, SourceSet),
        evidence: &mut Evidence,
    ) -> Result<(), Error> {
        let clock = self.session.clock();
        let mut candidate_sources = SourceSet::default();
        let (id, channel) = guarded_poll!(evidence, {
            check_context(ctx, clock)?;
            let result = self
                .nat_write_inventory(ctx, &purchase.scope, READ, &sources, evidence)
                .await;
            if result.as_ref().is_err_and(|error| {
                error
                    .api_error()
                    .is_some_and(|api| api.code() == "InvalidResponse")
            }) {
                output.nat_instance = None;
            }
            let (rows, inventory) = result?;
            check_sources(evidence, &sources).inspect_err(|_| output.nat_instance = None)?;
            sources = purchase.scope.sources.clone();
            sources.extend(&inventory);
            let mut candidates = rows
                .into_iter()
                .filter(|row| row.nat_name == input.name && !purchase.baseline.contains(&row.uuid));
            if let Some(row) = candidates.next() {
                if candidates.next().is_some()
                    || row.vpc.uuid != input.vpc_id
                    || row.nat_package.uuid != input.package_id
                    || output
                        .nat_instance
                        .as_ref()
                        .is_some_and(|previous| previous.uuid != row.uuid)
                {
                    output.nat_instance = None;
                    return Err(invalid(OP, evidence));
                }
                let row = output.nat_instance.insert(row);
                candidate_sources = inventory;
                check_context(ctx, clock)?;
                if row.status == "ERROR" {
                    return Err(if accepted {
                        typed_error(
                            ErrorClass::Failed,
                            "WriteFailed",
                            "network.CreateNATInstance: NAT reached ERROR",
                            evidence,
                        )
                    } else {
                        Error::new(ErrorClass::NotSettled)
                    });
                }
                if row.status == "ACTIVE" {
                    let observed = self
                        .nat_billing(ctx, &row.uuid, &purchase.sku, &sources, evidence)
                        .await;
                    if let Err(error) = check_sources(evidence, &sources) {
                        output.nat_instance = None;
                        return Err(error);
                    }
                    let (state, inventory) = observed?;
                    sources.extend(&inventory);
                    if let Some(state) = state {
                        output.auto_renew = Some(state.auto_renew);
                        check_context(ctx, clock)?;
                        if !accepted {
                            return Err(Error::new(ErrorClass::NotSettled));
                        }
                        if !state.auto_renew {
                            return Ok(());
                        }
                        break (row.uuid.clone(), state.channel);
                    }
                }
            }
            sources.extend(&candidate_sources);
            tick(ctx, clock, PROVISIONING_INTERVAL).await?;
        });
        self.disable_nat_renewal(
            ctx,
            &id,
            &purchase.sku,
            channel,
            (&mut output.auto_renew, &sources),
            evidence,
        )
        .await
    }

    async fn nat_billing(
        &self,
        ctx: &RequestContext,
        id: &str,
        sku: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(Option<BillingState>, SourceSet), Error> {
        let resources = billing_resources::list_with_sources(&self.session, ctx, sources, evidence)
            .await
            .map_err(|error| *error)?;
        check_sources(evidence, sources)?;
        let inventory = resources.sources().map_err(|error| *error)?;
        let mut matches = resources
            .rows(evidence)
            .map_err(|error| *error)?
            .filter(|(row, _)| {
                row.product == "vserver" && row.artifact_type == "nat" && row.artifact_id == id
            });
        let Some((row, period)) = matches.next() else {
            return Ok((None, inventory.clone()));
        };
        let [element] = row.billing_elements.as_slice() else {
            return Err(invalid(OP, evidence));
        };
        let channel = row.channel.ok_or_else(|| invalid(OP, evidence))?;
        let auto_renew = match (row.renew_type.as_str(), period) {
            ("MANUAL", RenewPeriod::Null) => false,
            ("AUTO-RENEW", RenewPeriod::Value(1)) => true,
            _ => return Err(invalid(OP, evidence)),
        };
        if matches.next().is_some()
            || row
                .status
                .as_deref()
                .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
                .as_deref()
                != Some("active")
            || row.billing_type != "PREPAID"
            || row.is_renewing == Some(true)
            || element.sku != sku
            || element
                .quantity
                .as_deref()
                .and_then(|raw| serde_json::from_str::<f64>(raw.get()).ok())
                != Some(1.0)
        {
            return Err(invalid(OP, evidence));
        }
        Ok((
            Some(BillingState {
                channel,
                auto_renew,
            }),
            inventory.clone(),
        ))
    }

    async fn disable_nat_renewal(
        &self,
        ctx: &RequestContext,
        id: &str,
        sku: &str,
        channel: i64,
        (auto_renew, sources): (&mut Option<bool>, &SourceSet),
        evidence: &mut Evidence,
    ) -> Result<(), Error> {
        let account =
            billing_resources::account_with_sources(&self.session, ctx, sources, evidence)
                .await
                .map_err(|error| *error)?;
        check_sources(evidence, sources)?;
        let clock = self.session.clock();
        check_context(ctx, clock)?;
        let sent = billing_resources::put_with_sources(
            &self.session,
            ctx,
            OP,
            &account,
            Setting {
                product: "vserver",
                artifact_type: "nat",
                artifact_id: id,
                channel,
                auto_renew_info: AutoRenewInfo {
                    is_enable: false,
                    period: 43200,
                },
            },
            sources,
            evidence,
        )
        .await;
        if let Err(failure) = &sent
            && failure.write_dispatch() == WriteDispatch::NotSent
        {
            return Err(sent
                .err()
                .map_or_else(|| invalid(OP, evidence), |failure| failure.into_parts().0));
        }
        let mut settlement_sources = sources.clone();
        let send_error = match sent {
            Ok(acknowledgement) => {
                settlement_sources.extend(&acknowledgement);
                None
            }
            Err(failure) => {
                let error = failure.into_parts().0;
                match billing_resources::renewal_rejection(&error) {
                    Ok(Some(RenewalRejection::WithSource(acknowledgement))) => {
                        settlement_sources.extend(acknowledgement)
                    }
                    Ok(Some(RenewalRejection::WithoutSource)) => return Err(error),
                    Ok(None) => {}
                    Err(crate::error::terminal::Refused)
                        if error
                            .internal_detail::<crate::wire::product::operation::BodyReadFailure>()
                            .is_some() => {}
                    Err(crate::error::terminal::Refused) => return Err(error.into_terminal()),
                }
                Some(if error.receipt_refused() {
                    error.into_terminal()
                } else {
                    error
                })
            }
        };
        let confirm = ctx.child_with_deadline(clock.monotonic_now() + RENEWAL_WAIT);
        let result = async {
            let mut parents = settlement_sources.clone();
            guarded_poll!(evidence, {
                check_context(&confirm, clock)?;
                let (observed, inventory) = self
                    .nat_billing(&confirm, id, sku, &parents, evidence)
                    .await?;
                let observed = observed.ok_or_else(|| invalid(OP, evidence))?;
                parents = settlement_sources.clone();
                parents.extend(&inventory);
                *auto_renew = Some(observed.auto_renew);
                if send_error.is_some() || !observed.auto_renew {
                    return check_context(&confirm, clock);
                }
                tick(&confirm, clock, RENEWAL_INTERVAL).await?;
            })
        }
        .await;
        match (send_error, result) {
            (None, result) => result,
            (Some(error), Ok(())) => Err(error),
            (Some(error), Err(confirm)) => Err(error.with_cause(confirm)),
        }
    }
}

#[cfg(test)]
mod renewal_source_tests {
    use super::*;
    use crate::testing::{Product, Response, Server, retry_clock, with_product_loopback};
    use crate::{Config, ConfigOptions, CredentialsProvider, Secret, Token};
    use std::{
        future::Future,
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    const LATER: &str = "nat-renewal-rotated-credential";

    struct Rotate(AtomicUsize);

    impl CredentialsProvider for Rotate {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
            let rotating = self.0.fetch_add(1, Ordering::Relaxed) >= 2;
            Box::pin(async move {
                Ok(Token::new(
                    Secret::new(if rotating {
                        LATER
                    } else {
                        "nat-renewal-initial-credential"
                    }),
                    None,
                ))
            })
        }

        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn nat_renewal_rechecks_rejection_before_reconciling() {
        const ACCOUNT: &str = r#"{"code":200,"data":{"accountId":12580}}"#;
        const MANUAL: &str = r#"{"code":200,"data":{"data":[{"product":"vserver","artifactType":"nat","artifactId":"nat-1","status":"active","billingType":"PREPAID","channel":3,"renewType":"MANUAL","renewPeriod":null,"billingElements":[{"sku":"nat.s-standard","quantity":1}]}]}}"#;
        for (trace, expected, observed) in [("ordinary", 3, Some(false)), (LATER, 2, None)] {
            let rejection = json!({"code":200,"data":{"successAll":false,"errorAutoRenewResources":[],"trace":trace}});
            let server = Server::start(
                [ACCOUNT, &rejection.to_string(), MANUAL]
                    .into_iter()
                    .map(|body| Response::Http {
                        status: "200 OK".into(),
                        headers: vec![("Content-Length".into(), body.len().to_string())],
                        body: body.as_bytes().to_vec(),
                    })
                    .collect(),
            );
            let options = ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_clock(retry_clock())
                .with_credentials_provider(Arc::new(Rotate(0.into())));
            let config =
                Config::new(with_product_loopback(Product::Billing, options, &server)).unwrap();
            let client = Client::new(&config);
            let (ctx, _) = RequestContext::new();
            let mut auto_renew = None;
            let result = crate::wire::product::exit::scope(async {
                client
                    .disable_nat_renewal(
                        &ctx,
                        "nat-1",
                        "nat.s-standard",
                        3,
                        (&mut auto_renew, &SourceSet::default()),
                        &mut Evidence::for_write(),
                    )
                    .await
            })
            .await;
            assert_eq!(server.requests(), expected);
            assert_eq!(
                result.unwrap_err().api_error().unwrap().code(),
                "AutoRenewRejected"
            );
            assert_eq!(auto_renew, observed);
        }
    }
    #[tokio::test]
    async fn truncated_renewal_write_refreshes_partial_before_returning_error() {
        let account = r#"{"code":200,"data":{"accountId":12580}}"#;
        let manual = r#"{"code":200,"data":{"data":[{"product":"vserver","artifactType":"nat","artifactId":"nat-1","status":"active","billingType":"PREPAID","channel":3,"renewType":"MANUAL","renewPeriod":null,"billingElements":[{"sku":"nat.s-standard","quantity":1}]}]}}"#;
        let response = |body: &str| Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        };
        let server = Server::start(vec![
            response(account),
            Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{}".to_vec()),
            response(manual),
        ]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_clock(retry_clock())
            .with_static_token(Secret::new("toy-token"));
        let config =
            Config::new(with_product_loopback(Product::Billing, options, &server)).unwrap();
        let client = Client::new(&config);
        let mut auto_renew = None;
        let result = crate::wire::product::exit::scope(async {
            client
                .disable_nat_renewal(
                    &RequestContext::new().0,
                    "nat-1",
                    "nat.s-standard",
                    3,
                    (&mut auto_renew, &SourceSet::default()),
                    &mut Evidence::for_write(),
                )
                .await
        })
        .await;
        let error = result.unwrap_err();
        assert_eq!(error.class(), ErrorClass::Api);
        assert_eq!(error.api_error().unwrap().code(), "InvalidResponse");
        assert_eq!(auto_renew, Some(false));
        assert_eq!(server.requests(), 3);
    }

    #[tokio::test]
    async fn transport_renewal_write_refreshes_partial_before_returning_error() {
        let account = r#"{"code":200,"data":{"accountId":12580}}"#;
        let manual = r#"{"code":200,"data":{"data":[{"product":"vserver","artifactType":"nat","artifactId":"nat-1","status":"active","billingType":"PREPAID","channel":3,"renewType":"MANUAL","renewPeriod":null,"billingElements":[{"sku":"nat.s-standard","quantity":1}]}]}}"#;
        let response = |body: &str| Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        };
        let server = Server::start(vec![response(account), Response::Close, response(manual)]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_clock(retry_clock())
            .with_static_token(Secret::new("toy-token"));
        let config =
            Config::new(with_product_loopback(Product::Billing, options, &server)).unwrap();
        let client = Client::new(&config);
        let mut auto_renew = None;
        let result = crate::wire::product::exit::scope(async {
            client
                .disable_nat_renewal(
                    &RequestContext::new().0,
                    "nat-1",
                    "nat.s-standard",
                    3,
                    (&mut auto_renew, &SourceSet::default()),
                    &mut Evidence::for_write(),
                )
                .await
        })
        .await;
        let error = result.unwrap_err();
        assert_eq!(error.class(), ErrorClass::Api);
        assert_eq!(error.api_error().unwrap().code(), "");
        assert_eq!(auto_renew, Some(false));
        assert_eq!(server.requests(), 3);
    }

    #[tokio::test]
    async fn nat_renewal_requires_the_rejection_source_even_when_the_code_is_screened() {
        let server = Server::start(
            [
                r#"{"code":200,"data":{"accountId":12580}}"#,
                r#"{"code":200,"data":{"successAll":false,"errorAutoRenewResources":[]}}"#,
                r#"{"code":200,"data":{"data":[]}}"#,
            ]
            .into_iter()
            .map(|body| Response::Http {
                status: "200 OK".into(),
                headers: vec![("Content-Length".into(), body.len().to_string())],
                body: body.as_bytes().to_vec(),
            })
            .collect(),
        );
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("AutoRenewRejected"));
        let config =
            Config::new(with_product_loopback(Product::Billing, options, &server)).unwrap();
        let client = Client::new(&config);
        let (ctx, _) = RequestContext::new();
        let mut auto_renew = None;
        let result = crate::wire::product::exit::scope(async {
            let filler = Evidence::new();
            let _held: Vec<_> = (0..511)
                .map(|_| filler.retain_test_receipt("test.occupy", b"{}").unwrap())
                .collect();
            client
                .disable_nat_renewal(
                    &ctx,
                    "nat-1",
                    "nat.s-standard",
                    3,
                    (&mut auto_renew, &SourceSet::default()),
                    &mut Evidence::for_write(),
                )
                .await
        })
        .await;
        let error = result.unwrap_err();
        assert_eq!(server.requests(), 2);
        assert!(auto_renew.is_none());
        assert_eq!(error.class(), ErrorClass::Api);
        assert!(error.receipt_refused());
        assert_eq!(error.api_error().unwrap().code(), "");
    }
}
