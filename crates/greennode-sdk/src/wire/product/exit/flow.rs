use crate::error::SafeText;
use crate::wire::product::{guard::SourceSet, request_roles, sender::Request};
use crate::wire::strict_json::{Shape, field_matches};
use crate::{ApiError, Error};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use sha2::Sha256;
use std::{
    borrow::Cow,
    cell::RefCell,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{Arc, Mutex, OnceLock},
};
use zeroize::Zeroizing;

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
    declared_empty: &'static [&'static str],
    exemption: Option<Exemption>,
}

tokio::task_local! {
    static FIXTURE: Arc<Fixture>;
    static LEDGER: RefCell<Ledger>;
}

pub(crate) async fn fixture_scope<T>(
    name: &'static str,
    declared_empty: &'static [&'static str],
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
        .scope(
            Arc::new(Fixture {
                name,
                declared_empty,
                exemption,
            }),
            future,
        )
        .await
}

pub(super) async fn screening_scope<T>(future: impl Future<Output = T>) -> T {
    let Ok(fixture) = FIXTURE.try_with(Arc::clone) else {
        return future.await;
    };
    LEDGER
        .scope(RefCell::new(Ledger::new(fixture)), async {
            let result = future.await;
            LEDGER.with(|ledger| ledger.borrow().check_pending());
            result
        })
        .await
}

#[derive(Clone, Copy)]
pub(in crate::wire::product) struct Occurrence {
    operation: &'static str,
    number: usize,
    checked: bool,
}

pub(in crate::wire::product) fn request(
    operation: &'static str,
    declared: bool,
) -> Option<Occurrence> {
    LEDGER
        .try_with(|ledger| {
            let mut ledger = ledger.borrow_mut();
            ledger.check_pending();
            ledger.requests += 1;
            assert!(
                ledger.requests <= MAX_REQUESTS,
                "flow check request limit exceeded"
            );
            let count = ledger.occurrences.entry(operation).or_insert(0);
            *count += 1;
            let number = *count;
            let checked = declared || ledger.fixture.declared_empty.contains(&operation);
            Occurrence {
                operation,
                number,
                checked,
            }
        })
        .ok()
}

type Field = (Fingerprint, &'static str);

pub(in crate::wire::product) struct Producer {
    operation: &'static str,
    disposition: Mutex<Disposition>,
}

enum Disposition {
    Pending,
    Discarded,
    Decoded(BTreeSet<Field>),
}

fn identity(producer: &Arc<Producer>) -> usize {
    Arc::as_ptr(producer) as usize
}

impl Producer {
    pub(in crate::wire::product) fn new(operation: &'static str) -> Self {
        Self {
            operation,
            disposition: Mutex::new(Disposition::Pending),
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

    pub(in crate::wire::product) fn decoded(
        self: &Arc<Self>,
        body: &[u8],
        shape: &Shape<'static>,
        leading: bool,
    ) {
        if self.is_decoded() {
            return;
        }
        let mut fields = BTreeSet::new();
        let raw = if leading {
            crate::go_json::raw_message(body)
                .ok()
                .flatten()
                .unwrap_or_default()
        } else {
            body
        };
        let normal = crate::model::wire::go_json(raw);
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
                shape,
                request_roles::FlowRole::ordinary("value"),
                &mut fields,
                0,
            );
        }
        self.publish(fields);
    }

    fn acknowledgement(self: &Arc<Self>, id: &str) {
        if !self.is_decoded() {
            let mut fields = BTreeSet::new();
            insert(
                &mut fields,
                Scalar::Text(id),
                request_roles::FlowRole::identifier("acknowledged ID"),
            );
            self.publish(fields);
        }
    }

    fn is_decoded(&self) -> bool {
        matches!(
            *self.disposition.lock().expect("flow disposition lock"),
            Disposition::Decoded(_)
        )
    }

    fn publish(self: &Arc<Self>, fields: BTreeSet<Field>) {
        let _ = LEDGER.try_with(|ledger| {
            let mut ledger = ledger.borrow_mut();
            if ledger.producers.contains_key(&identity(self)) {
                ledger.charge(fields.len());
            }
        });
        *self.disposition.lock().expect("flow disposition lock") = Disposition::Decoded(fields);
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
                for (name, value) in object(raw) {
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
            let Disposition::Decoded(fields) = &*disposition else {
                return;
            };
            ledger.borrow_mut().register(self, fields.len());
        });
    }
}

pub(in crate::wire::product) fn record_acknowledgement(
    request: Option<&crate::wire::product::absence::RequestIdentity>,
    id: &str,
) {
    if let Some(producer) =
        request.and_then(crate::wire::product::absence::RequestIdentity::flow_producer)
    {
        producer.acknowledgement(id);
    }
}

fn insert(fields: &mut BTreeSet<Field>, value: Scalar<'_>, role: request_roles::FlowRole) {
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
        fields.len() <= MAX_FIELDS,
        "flow check response operand limit exceeded"
    );
}

struct Ledger {
    fixture: Arc<Fixture>,
    producers: BTreeMap<usize, Arc<Producer>>,
    fields: usize,
    occurrences: BTreeMap<&'static str, usize>,
    requests: usize,
}

impl Ledger {
    fn new(fixture: Arc<Fixture>) -> Self {
        Self {
            fixture,
            producers: BTreeMap::new(),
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
        let mut candidates = BTreeMap::new();
        for (id, producer) in &self.producers {
            let disposition = producer.disposition.lock().expect("flow disposition lock");
            let Disposition::Decoded(fields) = &*disposition else {
                continue;
            };
            let allowed = declared.contains(id);
            for &(value, field) in fields {
                let candidate = Candidate {
                    producer: producer.operation,
                    field,
                    allowed,
                };
                candidates
                    .entry(value)
                    .and_modify(|previous: &mut Candidate| previous.allowed |= allowed)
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
    path: &[&str],
    request: &Request,
    url: &url::Url,
    headers: &http::HeaderMap,
) -> Result<(), Box<Error>> {
    if !occurrence.checked {
        return Ok(());
    }
    LEDGER.with(|ledger| {
        let ledger = ledger.borrow();
        let candidates = ledger.matches(sources)?;
        if candidates.is_empty() {
            return Ok(());
        }
        let exemption = ledger.fixture.exemption.as_ref().filter(|exemption| {
            exemption.operation == occurrence.operation && exemption.occurrence == occurrence.number
        });
        let check = |slot: &str, operand: Scalar<'_>| {
            let exact = operand.exact();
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
            if let Ok(raw) = serde_json::from_str::<&RawValue>(&value) {
                check_json(raw, &mut slot, &check, 0)?;
            }
            check(&slot, Scalar::Text(&value))?;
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
        if let Ok(raw) = serde_json::from_slice::<&RawValue>(&request.body) {
            slot.push_str("body");
            check_json(raw, &mut slot, &check, 0)?;
        }
        Ok(())
    })
}

fn wipe_cow(input: Cow<'_, str>) -> Zeroizing<String> {
    Zeroizing::new(input.into_owned())
}

fn shrink_slot(slot: &mut String, length: usize) {
    let tail = Zeroizing::new(slot.split_off(length));
    slot.extend(std::iter::repeat_n('\0', tail.len()));
    slot.truncate(length);
}

fn check_json(
    raw: &RawValue,
    slot: &mut String,
    check: &impl Fn(&str, Scalar<'_>) -> Result<(), Box<Error>>,
    depth: usize,
) -> Result<(), Box<Error>> {
    use std::fmt::Write;
    assert!(depth < 128, "flow check request nesting limit exceeded");
    let before = slot.len();
    match raw.get().as_bytes().first() {
        Some(b'{') => {
            for (key, child) in object(raw) {
                slot.push('/');
                for ch in key.0.chars() {
                    match ch {
                        '~' => slot.push_str("~0"),
                        '/' => slot.push_str("~1"),
                        _ => slot.push(ch),
                    }
                }
                check_json(child, slot, check, depth + 1)?;
                shrink_slot(slot, before);
            }
        }
        Some(b'[') => {
            for (index, child) in array(raw).into_iter().enumerate() {
                write!(slot, "/{index}").expect("string write is infallible");
                check_json(child, slot, check, depth + 1)?;
                shrink_slot(slot, before);
            }
        }
        _ => scalar(raw, |value| check(slot, value))?,
    }
    Ok(())
}

struct Key(Zeroizing<String>);

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|text| Self(Zeroizing::new(text)))
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.as_str().cmp(other.0.as_str())
    }
}

fn object(raw: &RawValue) -> BTreeMap<Key, &RawValue> {
    serde_json::from_str(raw.get()).unwrap_or_else(|_| panic!("invalid flow check object"))
}

fn array(raw: &RawValue) -> Vec<&RawValue> {
    serde_json::from_str(raw.get()).unwrap_or_else(|_| panic!("invalid flow check array"))
}

fn scalar<E>(raw: &RawValue, check: impl FnOnce(Scalar<'_>) -> Result<(), E>) -> Result<(), E> {
    let value = raw.get();
    match value.as_bytes().first() {
        Some(b'"') => {
            let text = Zeroizing::new(
                serde_json::from_str::<String>(value)
                    .unwrap_or_else(|_| panic!("invalid flow check string")),
            );
            check(Scalar::Text(&text))
        }
        Some(b'-' | b'0'..=b'9') => check(Scalar::Number(value)),
        Some(b't' | b'f') => check(Scalar::Boolean(value)),
        _ => Ok(()),
    }
}
