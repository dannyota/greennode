use std::collections::HashSet;

use http::Method;
use serde::Serialize;
use serde_json::json;

use crate::pricing::GetQuoteOutput;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet, decide_with_sources},
    options::PathIds,
};
use crate::{Error, ErrorClass, Failure, RecoveryAction, RequestContext, WriteDispatch};

use super::quotes::{create_quote, resize_bodies};
use super::wire::{Redact, api, invalid};
use super::write::{
    CREATE_UNKNOWN, Mutation, Settlement, available, client_error, finish, in_use, named, not_sent,
    safe, screen_state, settlement_error,
};
use super::{Client, CreateVolumeInput, ResizeVolumeInput, UnexpectedStatus, Volume, path_id};

const CREATE: Mutation = Mutation {
    id: "volume.CreateVolume",
    route: "v2/{}/volumes",
    method: Method::POST,
    once: true,
};
const RESIZE: Mutation = Mutation {
    id: "volume.ResizeVolume",
    route: "v2/{}/volumes/{}/resize",
    method: Method::PUT,
    once: true,
};

/// The created volume and price used for the cap.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CreateVolumeOutput {
    /// Last confirmed volume, or just its UUID and requested name.
    pub volume: Volume,
    /// Quoted monthly price in VND.
    pub monthly_price: f64,
}

crate::wire::product::output::public_fields!(CreateVolumeOutput {
    volume,
    monthly_price
});

impl Redact for CreateVolumeOutput {
    fn redact(&mut self, evidence: &Evidence) {
        self.volume.redact(evidence);
    }
}

/// The resized volume and adjustment used for the price cap.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ResizeVolumeOutput {
    /// Last observed or pre-resize volume.
    pub volume: Volume,
    /// Quoted price adjustment in VND.
    pub quoted_adjustment: f64,
}

crate::wire::product::output::public_fields!(ResizeVolumeOutput {
    volume,
    quoted_adjustment
});

impl Redact for ResizeVolumeOutput {
    fn redact(&mut self, evidence: &Evidence) {
        self.volume.redact(evidence);
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Creates a volume after checking its exact name and price cap.
    pub async fn create_volume(
        &self,
        ctx: &RequestContext,
        input: CreateVolumeInput,
    ) -> Result<CreateVolumeOutput, Failure<CreateVolumeOutput>> {
        crate::wire::product::exit::finish!("volume.CreateVolume", async {
            crate::wire::product::exit::record_origins!(self.session, input, CreateVolumeInput; name, zone_id, size, volume_type_id, encryption_type_id, auto_renew, max_price, no_wait);
            let mut evidence = Evidence::for_write();
            if input.name.is_empty() {
                return Err(not_sent(invalid(
                    "vngcloud: invalid input: volume.CreateVolume requires Name",
                )));
            }
            max_price(&CREATE, input.max_price).map_err(not_sent)?;
            let quote = create_quote(CREATE.id, &input).map_err(not_sent)?;
            let mut body = json!({
                "name": input.name, "size": input.size, "volumeTypeId": input.volume_type_id,
                "zoneId": input.zone_id, "isEnableAutoRenew": input.auto_renew,
            });
            if !input.encryption_type_id.is_empty() {
                body["encryptionType"] = json!(input.encryption_type_id);
            }
            self.guard_body(ctx, &mut evidence, &body)
                .map_err(not_sent)?;
            let dup_sources = self
                .refuse_duplicate(ctx, &input.name, &mut evidence)
                .await
                .map_err(not_sent)?;
            let quote = self
                .request_volume_quote_source(ctx, quote, &mut evidence, &dup_sources)
                .await
                .map_err(not_sent)?;
            let (monthly, price_sources) =
                check_price(&CREATE, &quote, input.max_price, &evidence).map_err(not_sent)?;
            drop(quote);
            let mut write_sources = dup_sources;
            write_sources.extend(&price_sources);
            let project = self.project(ctx, &mut evidence).await.map_err(not_sent)?;
            let recovery = RecoveryAction::CheckExistingVolume;
            let ack = self
                .send_write::<CreateVolumeOutput>(
                    ctx,
                    &CREATE,
                    &[&project],
                    Some(&body),
                    &write_sources,
                    &mut evidence,
                )
                .await
                .map_err(|failure| {
                    let (error, _, dispatch) = failure.into_parts();
                    let error = if dispatch == WriteDispatch::MayHaveBeenSent
                        && !client_error(&error)
                    {
                        error.with_recovery_action(recovery, |text| evidence.text_reflects(text))
                    } else {
                        error
                    };
                    Failure::new(error, None, dispatch)
                })?;
            let ids = if input.no_wait {
                PathIds::WithUnderscore
            } else {
                PathIds::Strict
            };
            let unusable = |message| {
                let error = api(CREATE.id, Some(202), "", message)
                    .screen_api(&|text| evidence.text_reflects(text));
                Failure::new(
                    error.with_recovery_action(recovery, |text| evidence.text_reflects(text)),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                )
            };
            let receipt = ack.receipt.ok_or_else(|| unusable(CREATE_UNKNOWN))?;
            let id = receipt
                .recheck(&evidence)
                .map_err(|_| unusable("create response had an unusable id"))?;
            if id.is_empty() {
                return Err(unusable(CREATE_UNKNOWN));
            }
            if !ids.allows(id) || evidence.id_reflects(id) {
                return Err(unusable("create response had an unusable id"));
            }
            let id = id.to_owned();
            let mut volume = Volume {
                uuid: id.clone(),
                name: input.name,
                ..Volume::default()
            };
            let result = if input.no_wait {
                Ok(())
            } else {
                self.settle(
                    ctx,
                    (CREATE.id, &id),
                    Settlement::Created(&receipt),
                    &SourceSet::default(),
                    &mut volume,
                    &mut evidence,
                )
                .await
            };
            if let Err(error) = receipt.recheck(&evidence) {
                return Err(Failure::new(
                    match result {
                        Err(timeout)
                            if timeout.recovery_action()
                                == Some(RecoveryAction::DoNotRepeatVolumeCreate) =>
                        {
                            *timeout
                        }
                        Err(auth) if auth.has_identity(ErrorClass::Auth) => {
                            settlement_error(*auth, CREATE.id, &id, None, Some(recovery), &evidence)
                        }
                        _ => settlement_error(
                            *error,
                            CREATE.id,
                            &id,
                            None,
                            Some(recovery),
                            &evidence,
                        ),
                    },
                    None,
                    WriteDispatch::MayHaveBeenSent,
                ));
            }
            finish(
                CreateVolumeOutput {
                    volume,
                    monthly_price: monthly,
                },
                result,
                &evidence,
                &CREATE,
                &id,
                Some(recovery),
                WriteDispatch::MayHaveBeenSent,
            )
        })
    }

    /// Grows a volume after checking its state, current size, and price cap.
    pub async fn resize_volume(
        &self,
        ctx: &RequestContext,
        input: ResizeVolumeInput,
    ) -> Result<ResizeVolumeOutput, Failure<ResizeVolumeOutput>> {
        crate::wire::product::exit::finish!("volume.ResizeVolume", async {
            crate::wire::product::exit::record_origins!(self.session, input, ResizeVolumeInput; volume_id, size, max_price, no_wait);
            let mut evidence = Evidence::for_write();
            path_id(RESIZE.id, "VolumeID", &input.volume_id).map_err(not_sent)?;
            if input.size == 0 {
                return Err(not_sent(invalid(
                    "vngcloud: invalid input: volume.ResizeVolume requires Size",
                )));
            }
            max_price(&RESIZE, input.max_price).map_err(not_sent)?;
            self.guard_inputs(
                ctx,
                &mut evidence,
                &[&input.volume_id],
                Some(&json!(input.size)),
            )
            .map_err(not_sent)?;
            let current = self
                .volume_source(ctx, &input.volume_id, &mut evidence)
                .await
                .map_err(not_sent)?;
            let volume_sources = current.sources().map_err(not_sent)?.clone();
            let volume_ref = current.recheck(&evidence).map_err(not_sent)?;
            screen_state(&evidence, volume_ref).map_err(not_sent)?;
            if !available(volume_ref) && !in_use(volume_ref) {
                let status = volume_ref.status.clone();
                return Err(not_sent(
                    decide_with_sources(&evidence, &volume_sources, |_| {
                        Box::new(
                            Error::new(ErrorClass::Api)
                                .with_detail(UnexpectedStatus)
                                .with_cause(api(
                                    "",
                                    None,
                                    "",
                                    &format!(
                                        "volume: unexpected status: volume.ResizeVolume: volume {} is {status:?}",
                                        input.volume_id
                                    ),
                                )),
                        )
                    })
                    .map_err(not_sent)?,
                ));
            }
            let prepared = current
                .try_map(&evidence, |volume| {
                    let (size, body, quote) = resize_bodies(RESIZE.id, &input, &volume)?;
                    Ok((volume, size, body, quote))
                })
                .map_err(not_sent)?;
            let (mut volume, size, body, quote_input) =
                prepared.into_checked(&evidence).map_err(not_sent)?;
            let quote = self
                .request_volume_quote_source(ctx, quote_input, &mut evidence, &volume_sources)
                .await
                .map_err(not_sent)?;
            let (adjustment, price_sources) =
                check_price(&RESIZE, &quote, input.max_price, &evidence).map_err(not_sent)?;
            drop(quote);
            let mut write_sources = volume_sources;
            write_sources.extend(&price_sources);
            let project = self.project(ctx, &mut evidence).await.map_err(not_sent)?;
            const CHECK: &str = "call GetVolume to check its status";
            if let Err(failure) = self
                .send_write::<ResizeVolumeOutput>(
                    ctx,
                    &RESIZE,
                    &[&project, &input.volume_id],
                    Some(&body),
                    &write_sources,
                    &mut evidence,
                )
                .await
            {
                let (error, _, dispatch) = failure.into_parts();
                if dispatch != WriteDispatch::MayHaveBeenSent || client_error(&error) {
                    return Err(Failure::new(error, None, dispatch));
                }
                return Err(Failure::new(
                    settlement_error(
                        error,
                        RESIZE.id,
                        &input.volume_id,
                        Some(CHECK),
                        None,
                        &evidence,
                    ),
                    safe(
                        ResizeVolumeOutput {
                            volume,
                            quoted_adjustment: adjustment,
                        },
                        &evidence,
                    ),
                    dispatch,
                ));
            }
            let result = if input.no_wait {
                Ok(())
            } else {
                self.settle(
                    ctx,
                    (RESIZE.id, &input.volume_id),
                    Settlement::Resized(size),
                    &SourceSet::default(),
                    &mut volume,
                    &mut evidence,
                )
                .await
            };
            finish(
                ResizeVolumeOutput {
                    volume,
                    quoted_adjustment: adjustment,
                },
                result,
                &evidence,
                &RESIZE,
                &input.volume_id,
                None,
                WriteDispatch::MayHaveBeenSent,
            )
        })
    }

    async fn refuse_duplicate(
        &self,
        ctx: &RequestContext,
        name: &str,
        evidence: &mut Evidence,
    ) -> Result<SourceSet, Box<Error>> {
        const MAX_PAGES: i64 = 50;
        let incomplete = |evidence: &Evidence, sources: &SourceSet| {
            decide_with_sources(evidence, sources, |_| {
                invalid("vngcloud: invalid input: volume.CreateVolume: could not confirm no volume has the requested name: incomplete inventory")
            })
            .unwrap_or_else(std::convert::identity)
        };
        let mut ids = HashSet::new();
        let mut expected = None;
        let mut sources = SourceSet::default();
        for page in 1..=MAX_PAGES {
            let guarded = self
                .volumes_source(ctx, name, page, evidence, &sources)
                .await
                .map_err(|error| {
                    if error.detail::<super::wire::LocalShapeFailure>().is_some() {
                        incomplete(evidence, &sources)
                    } else {
                        error
                    }
                })?;
            sources.extend(guarded.sources()?);
            let result = guarded.into_checked(evidence)?;
            let count =
                i64::try_from(result.items.len()).map_err(|_| incomplete(evidence, &sources))?;
            let totals = (result.total_page, result.total_item, result.page_size);
            if result.page != page
                || result.page_size <= 0
                || count > result.page_size
                || !(0..=MAX_PAGES).contains(&result.total_page)
                || result.total_item < 0
                || totals != *expected.get_or_insert(totals)
                || (count == 0 && (result.total_item != 0 || page != 1 || result.total_page > 1))
            {
                return Err(incomplete(evidence, &sources));
            }
            for row in result.items {
                if !super::inventory::response_id(&row.uuid)
                    || row.name.is_empty()
                    || !ids.insert(row.uuid)
                {
                    return Err(incomplete(evidence, &sources));
                }
                if row.name == name {
                    return Err(decide_with_sources(evidence, &sources, |_| {
                        invalid(
                            "vngcloud: invalid input: volume.CreateVolume: a volume with the requested name already exists",
                        )
                    })?);
                }
            }
            let seen = i64::try_from(ids.len()).map_err(|_| incomplete(evidence, &sources))?;
            if seen > result.total_item || (result.total_page == 0 && seen != 0) {
                return Err(incomplete(evidence, &sources));
            }
            if page >= result.total_page {
                return if seen == result.total_item {
                    decide_with_sources(evidence, &sources, |_| sources.clone())
                } else {
                    Err(incomplete(evidence, &sources))
                };
            }
        }
        Err(incomplete(evidence, &sources))
    }
}

fn max_price(operation: &Mutation, cap: f64) -> Result<(), Box<Error>> {
    if !cap.is_finite() || cap < 0.0 {
        return Err(invalid(format!(
            "vngcloud: invalid input: {}: MaxPrice must be finite and nonnegative",
            operation.id
        )));
    }
    Ok(())
}

fn check_price(
    operation: &Mutation,
    quote: &Guarded<GetQuoteOutput>,
    cap: f64,
    evidence: &Evidence,
) -> Result<(f64, SourceSet), Box<Error>> {
    let quoted = quote.recheck(evidence)?.optimum_price;
    let priced = Guarded::price_from(quote, evidence, quoted, cap).map_err(|_| withheld_price())?;
    let price_sources = priced.sources().map_err(|_| withheld_price())?.clone();
    let (quoted, cap) = priced
        .into_checked(evidence)
        .map_err(|_| withheld_price())?;
    let (class, message) = if quoted <= 0.0 {
        (
            ErrorClass::Unpriced,
            format!(
                "vngcloud: quote priced the order at 0; refusing to order an unpriced paid resource: {}: quote {quoted} VND",
                operation.id
            ),
        )
    } else if quoted > cap {
        (
            ErrorClass::PriceAboveMax,
            format!(
                "vngcloud: quoted price is above MaxPrice: {}: quote {quoted:.0} VND exceeds MaxPrice {cap:.0} VND",
                operation.id
            ),
        )
    } else {
        return Ok((quoted, price_sources));
    };
    if evidence.text_reflects(&message) {
        return Err(withheld_price());
    }
    Err(decide_with_sources(evidence, &price_sources, |_| {
        Box::new(named(class, &message))
    })?)
}

fn withheld_price() -> Box<Error> {
    Box::new(api(
        "pricing.GetQuote",
        None,
        "InvalidResponse",
        "invalid quote response; body withheld",
    ))
}
