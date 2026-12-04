use serde::Deserialize;
use std::time::Duration;

use super::{DELETE, TWO_SECONDS};
use crate::model::wire::WireField;
use crate::monitor::inventory::{PAGE, Page, plain};
use crate::monitor::mutation::Mutation;
use crate::monitor::settlement::{NAME_PAGE_CAP, Names, Wait, name_failure};
use crate::monitor::wire::{ReadGuards, decode_typed as decode};
use crate::monitor::{Alarm, Client, LogProject};
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, ErrorClass, PagedList, RequestContext};

macro_rules! object {
    ($($name:literal $(=> $shape:expr)?),+ $(,)?)=>{Shape::Object(&[$(ShapeField {name:$name,shape:object!(@shape $($shape)?) }),+])};
    (@shape $shape:expr)=>{$shape};(@shape)=>{Shape::Any};
}

#[derive(Clone, Copy)]
pub(super) enum AlarmIdentity<'a> {
    Acknowledged(&'a crate::wire::product::guard::AcknowledgedId),
    Id(&'a str),
    Name(&'a str),
}

impl Client {
    pub(in crate::monitor) async fn read_guarded_log_project(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        id: &str,
        evidence: &mut Evidence,
        upstream: &SourceSet,
    ) -> Result<(LogProject, SourceSet), Error> {
        const PROJECT: Shape<'static> = object!(
            "id",
            "name",
            "description",
            "status",
            "billingStatus",
            "projectType",
            "createdAt"
        );
        let read = plain(mutation.id, "log-api/v1/projects/{}");
        self.read_source(
            ctx,
            &read,
            (&[id], &[]),
            evidence,
            ReadGuards {
                sources: Some(upstream),
                ..ReadGuards::default()
            },
            |raw, evidence| {
                let project: LogProject = decode(&raw, &PROJECT, &read, evidence)?;
                if project.id != id
                    || evidence.id_reflects(&project.id)
                    || [
                        &project.project_name,
                        &project.project_description,
                        &project.status,
                        &project.billing_status,
                        &project.project_type,
                        &project.created_at,
                    ]
                    .into_iter()
                    .any(|text| evidence.text_reflects(text))
                {
                    return Err(mutation.invalid(200, evidence));
                }
                Ok(project)
            },
        )
        .await
    }

    pub(super) async fn log_alarm_guard(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        id: &str,
        evidence: &mut Evidence,
        upstream: &SourceSet,
    ) -> Result<(Alarm, SourceSet), Error> {
        let read = plain(mutation.id, "vmonitor-api/api/v1/alarms/{}");
        let (alarm, proof) = self
            .read_source(
                ctx,
                &read,
                (&[id], &[]),
                evidence,
                ReadGuards {
                    sources: Some(upstream),
                    ..ReadGuards::default()
                },
                |raw, evidence| {
                    #[derive(Deserialize)]
                    struct Envelope {
                        data: Alarm,
                    }
                    let found: Envelope = decode(&raw, &ALARM_ENVELOPE, &read, evidence)?;
                    if found.data.id != id {
                        return Err(mutation.invalid(200, evidence));
                    }
                    check_alarm_output(&found.data, mutation, evidence)?;
                    Ok(found.data)
                },
            )
            .await?;
        if alarm.kind != "Log" {
            return Err(crate::monitor::wire::input_error(format!(
                "vngcloud: invalid input: {} requires AlarmID a log alarm",
                mutation.id
            )));
        }
        Ok((alarm, proof))
    }

    pub(super) async fn find_log_alarm(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        name: &str,
        evidence: &mut Evidence,
        upstream: &SourceSet,
    ) -> Result<(Option<Alarm>, SourceSet), Error> {
        let mut sources = upstream.clone();
        let mut pages = SourceSet::default();
        let mut names = Names::new(1);
        for page in 1..=NAME_PAGE_CAP {
            let (values, proof) = self
                .log_alarm_page(ctx, mutation, name, page, evidence, &sources)
                .await?;
            sources.extend(&proof);
            pages.extend(&proof);
            if let Some(end) = ctx.check(self.session.clock()) {
                return Err(end.into());
            }
            if names.page(
                page,
                values,
                name,
                |alarm| (&alarm.id, &alarm.name),
                mutation,
                evidence,
            )? {
                let found = names.result();
                if let Some(alarm) = &found {
                    check_alarm_output(alarm, mutation, evidence)?;
                }
                return decide_with_sources(evidence, &sources, |_| (found, pages))
                    .map_err(|error| *error);
            }
        }
        Err(name_failure(mutation, evidence))
    }

    async fn log_alarm_page(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        name: &str,
        page: i64,
        evidence: &mut Evidence,
        upstream: &SourceSet,
    ) -> Result<(PagedList<Alarm>, SourceSet), Error> {
        let read = plain(mutation.id, "vmonitor-api/api/v1/alarms/list");
        let page = page.to_string();
        let query = [
            ("type-alarm", "Log"),
            ("name", name),
            ("status", ""),
            ("severity", ""),
            ("page", page.as_str()),
            ("size", "10000"),
        ];
        self.read_source(
            ctx,
            &read,
            (&[], &query),
            evidence,
            ReadGuards {
                sources: Some(upstream),
                ..ReadGuards::page()
            },
            |raw, evidence| {
                let values: Page<Alarm> = decode(&raw, &PAGE, &read, evidence)?;
                let mut values = values.into_page(true, &read, evidence)?;
                for alarm in &mut values.items {
                    alarm.kind = "Log".into();
                    alarm.metric_mapping_id.clear();
                    check_alarm_output(alarm, mutation, evidence)?;
                }
                Ok(values)
            },
        )
        .await
    }

    pub(super) async fn wait_log_alarm(
        &self,
        parent: &RequestContext,
        mutation: &Mutation,
        identity: AlarmIdentity<'_>,
        evidence: &mut Evidence,
        last: &mut Alarm,
        (stable, mut sources): (SourceSet, SourceSet),
    ) -> Result<(), Error> {
        let mut wait = Wait::new(
            parent,
            self.session.clock(),
            TWO_SECONDS,
            Duration::from_secs(120),
        );
        crate::wire::product::guard::guarded_poll!(evidence, {
            let ctx = wait.next().await?;
            let (value, proof) = match identity {
                AlarmIdentity::Acknowledged(acknowledged) => {
                    let id = acknowledged.recheck(evidence).map_err(|error| *error)?;
                    let (alarm, proof) = self
                        .log_alarm_guard(ctx, mutation, id, evidence, &sources)
                        .await?;
                    (Some(alarm), proof)
                }
                AlarmIdentity::Id(id) => {
                    let (alarm, proof) = self
                        .log_alarm_guard(ctx, mutation, id, evidence, &sources)
                        .await?;
                    (Some(alarm), proof)
                }
                AlarmIdentity::Name(name) => {
                    self.find_log_alarm(ctx, mutation, name, evidence, &sources)
                        .await?
                }
            };
            sources.clone_from(&stable);
            sources.extend(&proof);
            wait.check()?;
            if let Some(alarm) = value {
                *last = alarm;
                match last.status.as_str() {
                    "ACTIVE" => {
                        return decide_with_sources(evidence, &sources, |_| ())
                            .map_err(|error| *error);
                    }
                    "ERROR" | "FAILED" => {
                        decide_with_sources(evidence, &sources, |_| ()).map_err(|error| *error)?;
                        return Err(Error::new(ErrorClass::Failed).with_outer_detail(format!(
                            "{}: log alarm reached status {}",
                            mutation.id, last.status
                        )));
                    }
                    _ => (),
                }
            }
        });
    }

    pub(super) async fn wait_alarm_absent(
        &self,
        parent: &RequestContext,
        id: &str,
        trigger: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<bool, Error> {
        let mut poll_sources = trigger.clone();
        let mut wait = Wait::new(
            parent,
            self.session.clock(),
            TWO_SECONDS,
            Duration::from_secs(30),
        );
        crate::wire::product::guard::guarded_poll!(evidence, {
            let ctx = wait.next().await?;
            let mut seen = 0_i64;
            let mut walk_sources = poll_sources.clone();
            let mut round_pages = SourceSet::default();
            for page in 1..=50 {
                let (values, proof) = self
                    .log_alarm_page(ctx, &DELETE, "", page, evidence, &walk_sources)
                    .await?;
                walk_sources.extend(&proof);
                round_pages.extend(&proof);
                if values.items.iter().any(|alarm| alarm.id == id) {
                    break;
                }
                seen = seen.saturating_add(i64::try_from(values.items.len()).unwrap_or(i64::MAX));
                if values.items.is_empty() || seen >= values.total_item {
                    wait.check()?;
                    let mut decision = trigger.clone();
                    decision.extend(&round_pages);
                    return decide_with_sources(evidence, &decision, |_| true)
                        .map_err(|error| *error);
                }
            }
            poll_sources.clone_from(trigger);
            poll_sources.extend(&round_pages);
        });
    }
}

pub(super) fn check_alarm_output(
    alarm: &Alarm,
    mutation: &Mutation,
    evidence: &Evidence,
) -> Result<(), Error> {
    let ids = [alarm.id.as_str(), alarm.metric_mapping_id.as_str()];
    let nested = alarm.log.as_ref().is_some_and(|detail| {
        [&detail.id, &detail.log_project_id]
            .into_iter()
            .chain(&detail.in_alarm)
            .chain(&detail.ok)
            .any(|id| evidence.id_reflects(id))
            || evidence.text_reflects(&detail.raw_log_search_query)
    });
    let mut copy = alarm.clone();
    let reflected =
        serde_json::to_value(alarm).map_or(true, |value| evidence.output_reflects(&value));
    if ids.iter().any(|id| evidence.id_reflects(id))
        || nested
        || reflected
        || !copy.redact(evidence)
    {
        return Err(mutation.invalid(200, evidence));
    }
    Ok(())
}

const ALARM_ENVELOPE: Shape<'static> = object!("data"=>object!("id","name","description","type","status","progressStatus","severity","metricMappingId","inAlarm","ok","alarmLog"));
