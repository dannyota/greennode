use crate::error::SafeText;
use crate::wire::product::{guard::SourceSet, request_roles, sender::Request};
use crate::wire::strict_json::{Shape, field_matches};
use crate::{ApiError, Error};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::value::RawValue;
use sha2::Sha256;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{Arc, Mutex, OnceLock},
};
use zeroize::Zeroizing;

mod json;
mod lifetime;
pub(crate) mod origin;
mod projection;
use json::{array, check_json, object, scalar, wipe_cow};
pub(in crate::wire::product) use lifetime::ReplyDisposition;
pub(in crate::wire::product) use projection::{
    record_acknowledgement, record_cached_projection, record_projection,
};

const MAX_PRODUCERS: usize = 4096;
const MAX_FIELDS: usize = 131_072;
const MAX_REQUESTS: usize = 8192;

type Fingerprint = [u8; 32];

fn fingerprint(tag: u8, value: &str) -> Fingerprint {
    static KEY: OnceLock<Zeroizing<[u8; 32]>> = OnceLock::new();
    let key = KEY.get_or_init(|| {
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(key.as_mut()).expect("flow check needs a random key");
        key
    });
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_ref()).expect("valid flow check key");
    mac.update(&[tag]);
    mac.update(value.as_bytes());
    mac.finalize().into_bytes().into()
}

#[derive(Clone, Copy)]
enum Scalar<'a> {
    Text(&'a str),
    Number(&'a str),
    Boolean(&'a str),
}

impl Scalar<'_> {
    fn exact(self) -> Fingerprint {
        match self {
            Self::Text(value) => fingerprint(b's', value),
            Self::Number(value) => fingerprint(b'n', value),
            Self::Boolean(value) => fingerprint(b'b', value),
        }
    }

    fn decimal(self, counterpart: bool) -> Option<Fingerprint> {
        let (value, is_number) = match self {
            Self::Text(value) => (value, false),
            Self::Number(value) => (value, true),
            Self::Boolean(_) => return None,
        };
        let digits = value.strip_prefix('-').unwrap_or(value);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let digits = digits.trim_start_matches('0');
        let tag = match (
            is_number ^ counterpart,
            value.starts_with('-') && !digits.is_empty(),
        ) {
            (true, false) => b'N',
            (true, true) => b'I',
            (false, false) => b'S',
            (false, true) => b'T',
        };
        Some(fingerprint(
            tag,
            if digits.is_empty() { "0" } else { digits },
        ))
    }
}

struct Exemption {
    operation: &'static str,
    occurrence: usize,
    slot: &'static str,
    value: Fingerprint,
}

struct Fixture {
    name: &'static str,
    exemption: Option<Exemption>,
}

tokio::task_local! {
    static FIXTURE: Arc<Fixture>;
    static LEDGER: RefCell<Ledger>;
}

pub(crate) async fn fixture_scope<T>(
    name: &'static str,
    exemption: Option<crate::testing::FlowExemption<'_>>,
    future: impl Future<Output = T>,
) -> T {
    let exemption = exemption.map(|entry| {
        assert!(
            entry.occurrence > 0,
            "flow check uses one-based occurrences"
        );
        Exemption {
            operation: entry.operation,
            occurrence: entry.occurrence,
            slot: entry.slot,
            value: Scalar::Text(entry.value).exact(),
        }
    });
    FIXTURE
        .scope(Arc::new(Fixture { name, exemption }), future)
        .await
}

pub(super) async fn screening_scope<T>(future: impl Future<Output = T>) -> T {
    if active() {
        return future.await;
    }
    let fixture = FIXTURE.try_with(Arc::clone).unwrap_or_else(|_| {
        Arc::new(Fixture {
            name: "full SDK suite",
            exemption: None,
        })
    });
    LEDGER
        .scope(RefCell::new(Ledger::new(fixture)), async {
            let result = future.await;
            LEDGER.with(|ledger| ledger.borrow().check_pending());
            result
        })
        .await
}

pub(crate) async fn composite_scope<T>(
    name: &'static str,
    exemption: Option<crate::testing::FlowExemption<'_>>,
    future: impl Future<Output = T>,
) -> T {
    fixture_scope(name, exemption, screening_scope(future)).await
}

#[derive(Clone, Copy)]
pub(in crate::wire::product) struct Occurrence {
    operation: &'static str,
    number: usize,
}

pub(in crate::wire::product) fn active() -> bool {
    LEDGER.try_with(|_| ()).is_ok()
}

fn origin(value: Scalar<'_>) {
    if matches!(value, Scalar::Text(text) if origin::sensitive_url(text)) {
        return;
    }
    let _ = LEDGER.try_with(|ledger| {
        let mut ledger = ledger.borrow_mut();
        if ledger.sealed {
            return;
        }
        let mut added = usize::from(ledger.origins.insert(value.exact()));
        if let Some(decimal) = value.decimal(false) {
            added += usize::from(ledger.origins.insert(decimal));
        }
        ledger.charge(added);
    });
}

pub(crate) fn contains_origin(value: &str) -> bool {
    let normalized = Zeroizing::new(crate::model::wire::go_json(value.as_bytes()).into_owned());
    LEDGER
        .try_with(|ledger| {
            let ledger = ledger.borrow();
            let value = Scalar::Text(&normalized);
            ledger.origins.contains(&value.exact())
                || value
                    .decimal(true)
                    .is_some_and(|number| ledger.origins.contains(&number))
        })
        .unwrap_or(false)
}

pub(crate) fn contains_boolean_origin(value: bool) -> bool {
    let value = Scalar::Boolean(if value { "true" } else { "false" });
    LEDGER
        .try_with(|ledger| ledger.borrow().origins.contains(&value.exact()))
        .unwrap_or(false)
}

pub(crate) fn origin_text(value: &str) {
    let normalized = Zeroizing::new(crate::model::wire::go_json(value.as_bytes()).into_owned());
    origin(Scalar::Text(&normalized));
}

pub(crate) fn origin_json(value: &[u8]) {
    let normalized = Zeroizing::new(crate::model::wire::go_json(value).into_owned());
    if let Ok(raw) = serde_json::from_str::<&RawValue>(&normalized) {
        let mut slot = Zeroizing::new(String::new());
        check_json(
            raw,
            &mut slot,
            &|path, value| {
                if !path.split('/').any(origin::sensitive_field) {
                    origin(value);
                }
                Ok(())
            },
            0,
        )
        .expect("origin collection is infallible");
    }
}

pub(in crate::wire::product) fn request(operation: &'static str) -> Option<Occurrence> {
    LEDGER
        .try_with(|ledger| {
            let mut ledger = ledger.borrow_mut();
            ledger.check_pending();
            ledger.sealed = true;
            ledger.requests += 1;
            assert!(
                ledger.requests <= MAX_REQUESTS,
                "flow check request limit exceeded"
            );
            let count = ledger.occurrences.entry(operation).or_insert(0);
            *count += 1;
            let number = *count;
            Occurrence { operation, number }
        })
        .ok()
}

type Field = (Fingerprint, &'static str);

pub(in crate::wire::product) struct Producer {
    operation: &'static str,
    disposition: Mutex<Disposition>,
}

enum Disposition {
    Unopened,
    Pending,
    Discarded,
    Decoded {
        fields: BTreeSet<Field>,
        projected: bool,
    },
}

fn identity(producer: &Arc<Producer>) -> usize {
    Arc::as_ptr(producer) as usize
}

impl Producer {
    pub(in crate::wire::product) fn new(operation: &'static str) -> Self {
        Self {
            operation,
            disposition: Mutex::new(Disposition::Unopened),
        }
    }

    pub(in crate::wire::product) fn begin(operation: &'static str) -> Option<Arc<Self>> {
        LEDGER
            .try_with(|ledger| {
                let producer = Arc::new(Self::new(operation));
                ledger.borrow_mut().register(&producer, 0);
                producer
            })
            .ok()
    }

    pub(in crate::wire::product) fn discard(&self) {
        *self.disposition.lock().expect("flow disposition lock") = Disposition::Discarded;
    }

    pub(in crate::wire::product) fn decoded(self: &Arc<Self>, body: &[u8]) {
        if matches!(
            *self.disposition.lock().expect("flow disposition lock"),
            Disposition::Decoded {
                projected: true,
                ..
            }
        ) {
            return;
        }
        let mut fields = BTreeSet::new();
        let normal = crate::model::wire::go_json(body);
        let owned;
        let text = match normal {
            Cow::Borrowed(text) => text,
            Cow::Owned(text) => {
                owned = Zeroizing::new(text);
                owned.as_str()
            }
        };
        if let Ok(raw) = serde_json::from_str::<&RawValue>(text) {
            self.collect(
                raw,
                &Shape::Any,
                request_roles::FlowRole::ordinary("value"),
                &mut fields,
                0,
            );
        }
        self.publish(fields, true);
    }

    fn record_identifier(self: &Arc<Self>, id: &str, label: &'static str) {
        let mut fields = BTreeSet::new();
        insert(
            &mut fields,
            Scalar::Text(id),
            request_roles::FlowRole::identifier(label),
        );
        self.publish(fields, false);
    }

    fn is_decoded(&self) -> bool {
        matches!(
            *self.disposition.lock().expect("flow disposition lock"),
            Disposition::Decoded { .. }
        )
    }

    fn publish(self: &Arc<Self>, added: BTreeSet<Field>, projected: bool) {
        let count = {
            let mut disposition = self.disposition.lock().expect("flow disposition lock");
            match &mut *disposition {
                Disposition::Decoded {
                    fields,
                    projected: prior,
                } => {
                    let before = fields.len();
                    fields.extend(added);
                    *prior |= projected;
                    fields.len() - before
                }
                _ => {
                    let count = added.len();
                    *disposition = Disposition::Decoded {
                        fields: added,
                        projected,
                    };
                    count
                }
            }
        };
        self.charge(count);
    }

    fn charge(self: &Arc<Self>, count: usize) {
        let _ = LEDGER.try_with(|ledger| {
            let mut ledger = ledger.borrow_mut();
            if ledger.producers.contains_key(&identity(self)) {
                ledger.charge(count);
            }
        });
    }

    fn collect(
        &self,
        raw: &RawValue,
        shape: &Shape<'static>,
        role: request_roles::FlowRole,
        fields: &mut BTreeSet<Field>,
        depth: usize,
    ) {
        assert!(depth < 128, "flow check response nesting limit exceeded");
        match raw.get().as_bytes().first() {
            Some(b'{') => {
                let entries = object(raw);
                let secret_address = json::secret_channel_address(self.operation, &entries);
                for (name, value) in entries {
                    if secret_address && field_matches("Address", &name.0) {
                        continue;
                    }
                    let (name, label, shape) = match shape {
                        Shape::Object(entries) => {
                            let Some(field) = entries
                                .iter()
                                .find(|field| field_matches(field.name, &name.0))
                            else {
                                continue;
                            };
                            (field.name, Some(field.name), &field.shape)
                        }
                        Shape::Any => (name.0.as_str(), None, &Shape::Any),
                        Shape::Array(_) => continue,
                    };
                    if let Some(role) = role.field(self.operation, name, label) {
                        self.collect(value, shape, role, fields, depth + 1);
                    }
                }
            }
            Some(b'[') => {
                let shape = match shape {
                    Shape::Array(shape) => shape,
                    Shape::Any => &Shape::Any,
                    Shape::Object(_) => return,
                };
                for value in array(raw) {
                    self.collect(value, shape, role, fields, depth + 1);
                }
            }
            _ => scalar(raw, |value| {
                insert(fields, value, role);
                Ok::<(), std::convert::Infallible>(())
            })
            .expect("infallible flow recording"),
        }
    }

    pub(in crate::wire::product) fn register_cached(self: &Arc<Self>) {
        let _ = LEDGER.try_with(|ledger| {
            let disposition = self.disposition.lock().expect("flow disposition lock");
            let Disposition::Decoded { fields, .. } = &*disposition else {
                return;
            };
            assert!(
                fields.len() <= MAX_FIELDS,
                "flow check response operand limit exceeded"
            );
            ledger.borrow_mut().register(self, fields.len());
        });
    }
}

fn insert(fields: &mut BTreeSet<Field>, value: Scalar<'_>, role: request_roles::FlowRole) {
    if matches!(value, Scalar::Text("[redacted]" | "<redacted>")) {
        return;
    }
    if fields.len() > MAX_FIELDS {
        return;
    }
    if role.declared
        || matches!(value, Scalar::Text(text) if text.len() >= 8 && text.bytes().any(|byte| !byte.is_ascii_digit()))
    {
        fields.insert((value.exact(), role.label));
    }
    if role.identifier
        && let Some(decimal) = value.decimal(false)
    {
        fields.insert((decimal, role.label));
    }
    assert!(
        fields.len() <= MAX_FIELDS || !active(),
        "flow check response operand limit exceeded"
    );
}

struct Ledger {
    fixture: Arc<Fixture>,
    origins: BTreeSet<Fingerprint>,
    sealed: bool,
    producers: BTreeMap<usize, Arc<Producer>>,
    cached_fields: BTreeMap<usize, BTreeSet<Field>>,
    fields: usize,
    occurrences: BTreeMap<&'static str, usize>,
    requests: usize,
}

impl Ledger {
    fn new(fixture: Arc<Fixture>) -> Self {
        Self {
            fixture,
            origins: BTreeSet::new(),
            sealed: false,
            producers: BTreeMap::new(),
            cached_fields: BTreeMap::new(),
            fields: 0,
            occurrences: BTreeMap::new(),
            requests: 0,
        }
    }

    fn register(&mut self, producer: &Arc<Producer>, fields: usize) {
        if self
            .producers
            .insert(identity(producer), producer.clone())
            .is_none()
        {
            assert!(
                self.producers.len() <= MAX_PRODUCERS,
                "flow check producer limit exceeded"
            );
            self.charge(fields);
        }
    }

    fn charge(&mut self, fields: usize) {
        self.fields += fields;
        assert!(
            self.fields <= MAX_FIELDS,
            "flow check operand limit exceeded"
        );
    }

    fn check_pending(&self) {
        for producer in self.producers.values() {
            assert!(
                !matches!(
                    *producer.disposition.lock().expect("flow disposition lock"),
                    Disposition::Pending
                ),
                "flow check {}: {} has no response disposition",
                self.fixture.name,
                producer.operation,
            );
        }
    }

    fn matches(
        &self,
        sources: Option<&SourceSet>,
        implicit_project: Option<(&str, &Producer)>,
    ) -> Result<BTreeMap<Fingerprint, Candidate>, Box<Error>> {
        let mut declared = BTreeSet::new();
        for receipt in sources.into_iter().flat_map(SourceSet::receipts) {
            let Some(request) = receipt.request() else {
                return Err(refusal(receipt.id, "receipt", "has no registered producer"));
            };
            if request.is_classified_source() {
                continue;
            }
            let Some(producer) = request.flow_producer() else {
                return Err(refusal(receipt.id, "receipt", "has no registered producer"));
            };
            let id = identity(producer);
            if !self.producers.contains_key(&id) || !producer.is_decoded() {
                return Err(refusal(receipt.id, "receipt", "has no registered producer"));
            }
            declared.insert(id);
        }
        let implicit_project =
            implicit_project.map(|(id, producer)| (Scalar::Text(id).exact(), producer));
        let mut candidates = BTreeMap::new();
        for (id, producer) in &self.producers {
            let disposition = producer.disposition.lock().expect("flow disposition lock");
            let Disposition::Decoded { fields, .. } = &*disposition else {
                continue;
            };
            let allowed = declared.contains(id);
            let fields = self.cached_fields.get(id).unwrap_or(fields);
            for &(value, field) in fields {
                let candidate = Candidate {
                    producer: producer.operation,
                    field,
                    allowed: allowed
                        || implicit_project.is_some_and(|(expected, source)| {
                            value == expected && std::ptr::eq(source, producer.as_ref())
                        }),
                };
                candidates
                    .entry(value)
                    .and_modify(|previous: &mut Candidate| previous.allowed |= candidate.allowed)
                    .or_insert(candidate);
            }
        }
        Ok(candidates)
    }
}

struct Candidate {
    producer: &'static str,
    field: &'static str,
    allowed: bool,
}

fn refusal(producer: &'static str, field: &'static str, issue: &str) -> Box<Error> {
    Box::new(Error::from_api(ApiError::without_fallback(
        producer,
        None,
        SafeText::new("ResponseSourceCheck", &[]),
        SafeText::new(&format!("response source {issue} ({field})"), &[]),
        false,
    )))
}

pub(in crate::wire::product) fn validate(
    occurrence: Occurrence,
    sources: Option<&SourceSet>,
    implicit_project: Option<(&str, &Producer)>,
    path: &[&str],
    request: &Request,
    url: &url::Url,
    headers: &http::HeaderMap,
) -> Result<(), Box<Error>> {
    LEDGER.with(|ledger| {
        let ledger = ledger.borrow();
        let candidates = ledger.matches(sources, implicit_project)?;
        if candidates.is_empty() {
            return Ok(());
        }
        let exemption = ledger.fixture.exemption.as_ref().filter(|exemption| {
            exemption.operation == occurrence.operation && exemption.occurrence == occurrence.number
        });
        let check = |slot: &str, operand: Scalar<'_>| {
            let exact = operand.exact();
            if ledger.origins.contains(&exact)
                || operand
                    .decimal(true)
                    .is_some_and(|value| ledger.origins.contains(&value))
            {
                return Ok(());
            }
            if exemption.is_some_and(|exemption| exemption.slot == slot && exemption.value == exact)
            {
                return Ok(());
            }
            let mut matches = Some(exact)
                .into_iter()
                .chain(operand.decimal(true))
                .filter_map(|key| candidates.get(&key));
            let Some(first) = matches.next() else {
                return Ok(());
            };
            if first.allowed || matches.any(|candidate| candidate.allowed) {
                return Ok(());
            }
            Err(refusal(first.producer, first.field, "was not declared"))
        };
        if url.path() == request.url.path() {
            for (index, value) in path.iter().enumerate() {
                check(&format!("path[{index}]"), Scalar::Text(value))?;
            }
        } else {
            for (index, segment) in url.path_segments().into_iter().flatten().enumerate() {
                let decoded = super::super::response::percent_decode(segment.as_bytes());
                let value = decoded
                    .as_deref()
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .unwrap_or(segment);
                check(&format!("path[{index}]"), Scalar::Text(value))?;
            }
        }
        let mut slot = Zeroizing::new(String::new());
        for (index, (key, value)) in url.query_pairs().enumerate() {
            let key = wipe_cow(key);
            let value = wipe_cow(value);
            slot.push_str(&format!("query[{index}]"));
            check_query(&value, &mut slot, &check)?;
            use zeroize::Zeroize;
            slot.zeroize();
            drop(key);
        }
        for (name, value) in headers {
            if request_roles::flow_ignored_header(name)
                || request
                    .credentials
                    .iter()
                    .any(|credential| credential.name == name)
            {
                continue;
            }
            if let Ok(value) = value.to_str() {
                check(&format!("header[{}]", name.as_str()), Scalar::Text(value))?;
            }
        }
        let normalized = Zeroizing::new(crate::model::wire::go_json(&request.body).into_owned());
        if let Ok(raw) = serde_json::from_str::<&RawValue>(&normalized) {
            slot.push_str("body");
            check_json(raw, &mut slot, &check, 0)?;
        }
        Ok(())
    })
}

fn check_query(
    value: &str,
    slot: &mut String,
    check: &impl Fn(&str, Scalar<'_>) -> Result<(), Box<Error>>,
) -> Result<(), Box<Error>> {
    let normalized = Zeroizing::new(crate::model::wire::go_json(value.as_bytes()).into_owned());
    if !crate::go_json::has_reserved_key(normalized.as_bytes())
        && let Ok(raw) = serde_json::from_str::<&RawValue>(&normalized)
    {
        check_json(raw, slot, check, 0)?;
    }
    check(slot, Scalar::Text(value))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod origin_scan;
