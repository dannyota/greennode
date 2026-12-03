mod acknowledgement;
mod cached;
mod proof;
mod receipt;

pub(crate) use self::{
    acknowledgement::DetachedAcknowledgement,
    cached::{CachedProof, CachedSources, CachedValue},
    receipt::{CleanReceipt, ReceiptPolicy},
};
pub(super) use self::{
    proof::{BoundId, Proof},
    receipt::ReceiptSlot,
};
pub(crate) use super::exit::{ReceiptClass, SourceSet};
use super::{
    evidence::Evidence,
    exit::{RetainedReceipt, SourceApproval},
    operation::{Operation, Output, Reflection, execute_with_evidence, unsafe_guard_response},
    options::Options,
    redirect,
    response::{BodyMatcher, ScanBudget},
    sender,
};
use crate::{Error, ErrorClass, wire::strict_json::Shape};
use http::StatusCode;

pub(crate) struct GuardOperation(Operation);

impl GuardOperation {
    pub(crate) fn new(mut operation: Operation) -> Self {
        assert!(matches!(operation.class, redirect::Classification::Read));
        operation.reflection = Reflection::Guard;
        Self(operation)
    }

    pub(super) fn applies(operation: &Operation, evidence: &Evidence) -> bool {
        matches!(operation.class, redirect::Classification::Read)
            && (operation.reflection == Reflection::Guard || evidence.guards_reads())
    }

    #[allow(clippy::result_large_err, clippy::too_many_arguments)]
    pub(crate) async fn execute<T: Output>(
        &self,
        runtime: sender::Runtime<'_>,
        base: &crate::endpoint::Base,
        options: &Options<'_>,
        path: &[&str],
        query: &[(&str, &str)],
        source: &dyn sender::BearerSource,
        evidence: &mut Evidence,
    ) -> Result<(StatusCode, Guarded<T>), crate::Failure<T>> {
        let (status, value) = execute_with_evidence(
            runtime,
            base,
            self,
            options,
            path,
            query,
            source,
            bytes::Bytes::new(),
            evidence,
        )
        .await?;
        let value = Guarded::latest(value, evidence)
            .map_err(|error| crate::Failure::new(*error, None, crate::WriteDispatch::NotAWrite))?;
        Ok((status, value))
    }
}

impl std::ops::Deref for GuardOperation {
    type Target = Operation;

    fn deref(&self) -> &Operation {
        &self.0
    }
}

#[derive(Clone, Copy)]
pub(super) struct DecisionPrice {
    quoted: f64,
    cap: f64,
}

impl DecisionPrice {
    fn reflects(self, matcher: &BodyMatcher<'_>) -> bool {
        let reflects = |text: &str| {
            !matcher.budget().credit(text.len()) || matcher.reflects(text.as_bytes(), false)
        };
        [self.quoted, self.cap].into_iter().any(|value| {
            crate::output_number::any_spelling(value, true, reflects)
                || reflects(&format!("{value:.0}"))
                || reflects(&crate::output_number::fixed_two(value))
        }) || reflects(&format!("{:.0} {:.0}", self.quoted, self.cap))
    }
}

pub(super) fn guard_refusal(id: &'static str) -> Box<Error> {
    Box::new(Error::new(ErrorClass::InvalidInput).with_cause(unsafe_guard_response(id)))
}

pub(super) fn check_proofs(
    proofs: &[RetainedReceipt],
    credentials: &super::evidence::SentCredentials,
) -> Option<Box<Error>> {
    check_proofs_with(
        proofs,
        credentials,
        &ScanBudget::for_decision(
            credentials
                .receipt_work_bytes()
                .saturating_add(proofs.iter().map(|proof| proof.input_bytes()).sum()),
        ),
    )
}

pub(super) fn check_proofs_with(
    proofs: &[RetainedReceipt],
    credentials: &super::evidence::SentCredentials,
    budget: &ScanBudget,
) -> Option<Box<Error>> {
    if proofs.is_empty() {
        return None;
    }
    if credentials.has_incomplete_signin() {
        return proofs.first().map(|proof| proof.refusal());
    }
    let setup = credentials
        .receipt_filter_work()
        .and_then(|work| work.checked_mul(2))
        .and_then(|work| work.checked_add(proofs.len()));
    if !setup.is_some_and(|work| budget.charge(work)) {
        return proofs.first().map(|proof| proof.refusal());
    }
    let pool = credentials.index_owner().receipt_pool();
    let mut retained = Vec::with_capacity(proofs.len());
    for proof in proofs {
        let Some(attached) = pool.as_ref().and_then(|pool| proof.attach(pool)) else {
            return Some(proof.refusal());
        };
        retained.push(attached);
    }
    #[cfg(test)]
    receipt_test_counts::LEGACY_SETUP.with(|count| count.set(count.get() + 1));
    let transport = credentials.transport_only();
    let guard = credentials.guard_credentials();
    let all = BodyMatcher::for_receipt(credentials, budget);
    let guard = BodyMatcher::for_receipt(&guard, budget);
    let transport = BodyMatcher::for_receipt(&transport, budget);
    retained.iter().find_map(|proof| {
        proof.policies().find_map(|policy| {
            let matcher = match policy {
                ReceiptPolicy::All => &all,
                ReceiptPolicy::Guard | ReceiptPolicy::BillingHistory => &guard,
                ReceiptPolicy::Transport | ReceiptPolicy::PrivateIssuance(_) => &transport,
            };
            proof.check(matcher)
        })
    })
}

fn retain_proofs(
    proofs: &[RetainedReceipt],
    evidence: &mut Evidence,
    carried: bool,
) -> Result<(), Box<Error>> {
    let checkpoint = evidence.guard_checkpoint();
    for proof in proofs {
        let kept = if carried {
            evidence.keep_carried(proof)
        } else {
            evidence.keep_proof(proof)
        };
        if !kept {
            evidence.discard_guards_after(checkpoint);
            return Err(Box::new(unsafe_guard_response(proof.id)));
        }
    }
    check_proofs(proofs, evidence.credentials())
        .map_or(Ok(()), Err)
        .inspect_err(|_| evidence.discard_guards_after(checkpoint))
}

pub(crate) struct Decision<'a>(&'a Evidence);

impl<'a> Decision<'a> {
    pub(crate) fn evidence(self) -> &'a Evidence {
        self.0
    }
}

pub(crate) fn decide<T>(
    evidence: &Evidence,
    evaluate: impl FnOnce(Decision<'_>) -> T,
) -> Result<T, Box<Error>> {
    decide_with_sources(evidence, &SourceSet::default(), evaluate)
}

pub(crate) fn decide_with_sources<T>(
    evidence: &Evidence,
    sources: &SourceSet,
    evaluate: impl FnOnce(Decision<'_>) -> T,
) -> Result<T, Box<Error>> {
    let bytes = evidence
        .read_proof_bytes(Some(sources))
        .saturating_add(sources.input_bytes().unwrap_or(0));
    let credentials = evidence.credentials();
    let budget = ScanBudget::for_decision(bytes.saturating_add(credentials.receipt_work_bytes()));
    let approval = approve_sources(sources, credentials, &budget)?;
    evidence
        .check_read_proofs_with_budget(credentials, &budget)
        .map_or(Ok(()), Err)?;
    approval
        .release(evaluate(Decision(evidence)))
        .ok_or_else(|| guard_refusal(""))
}

pub(super) fn check_attempt_sources(
    sources: &SourceSet,
    credentials: &super::evidence::SentCredentials,
) -> Result<(), Box<Error>> {
    let bytes = sources.input_bytes().ok_or_else(|| guard_refusal(""))?;
    let budget = ScanBudget::for_decision(bytes.saturating_add(credentials.receipt_work_bytes()));
    #[cfg(test)]
    receipt_test_counts::DECLARED_ATTEMPTS.with(|count| count.set(count.get() + 1));
    super::exit::check_sources(sources, credentials, &budget).map(|_| ())
}

fn approve_sources(
    sources: &SourceSet,
    credentials: &super::evidence::SentCredentials,
    budget: &ScanBudget,
) -> Result<SourceApproval, Box<Error>> {
    if sources.is_empty() {
        credentials
            .prepare_matcher_with(Some(budget))
            .ok_or_else(|| guard_refusal(""))?;
    }
    super::exit::check_sources(sources, credentials, budget)
}

pub(crate) struct Guarded<T> {
    value: T,
    proofs: Vec<RetainedReceipt>,
    sources: SourceSet,
}

impl Clone for Guarded<()> {
    fn clone(&self) -> Self {
        Self {
            value: (),
            proofs: self.proofs.clone(),
            sources: self.sources.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct AcknowledgedId {
    id: std::sync::Arc<BoundId>,
    proof: RetainedReceipt,
}

crate::error::debug_record!(AcknowledgedId unit);

impl AcknowledgedId {
    fn new(id: &str, proof: RetainedReceipt) -> Result<Self, Box<Error>> {
        let id = proof
            .keep_acknowledged_id(id)
            .ok_or_else(|| proof.refusal())?;
        #[cfg(any(test, feature = "test-support"))]
        super::exit::flow::record_acknowledgement(proof.request(), &id.value);
        Ok(Self { id, proof })
    }

    pub(super) fn attach(&self, evidence: &Evidence) -> Result<Self, Box<Error>> {
        let proof = evidence
            .receipt_pool()
            .and_then(|pool| self.proof.attach(&pool))
            .ok_or_else(|| {
                self.id
                    .revoked
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                self.proof.refusal()
            })?;
        Ok(Self {
            id: self.id.clone(),
            proof,
        })
    }

    pub(crate) fn recheck<'a>(&'a self, evidence: &Evidence) -> Result<&'a str, Box<Error>> {
        let credentials = evidence.credentials();
        let budget = ScanBudget::for_decision(
            self.input_bytes(true)
                .saturating_add(credentials.receipt_work_bytes()),
        );
        match self.refusal(credentials, &budget) {
            Some(error) => Err(error),
            None => Ok(self.id.value.as_str()),
        }
    }

    pub(super) fn input_bytes(&self, include_body: bool) -> usize {
        let body = if include_body {
            self.proof.input_bytes()
        } else {
            0
        };
        self.id.value.len().saturating_add(body)
    }

    pub(super) fn matches_receipt(&self, proof: &RetainedReceipt) -> bool {
        self.proof.same_receipt(proof)
    }

    pub(super) fn refusal(
        &self,
        credentials: &super::evidence::SentCredentials,
        budget: &ScanBudget,
    ) -> Option<Box<Error>> {
        use std::sync::atomic::Ordering;
        if self.id.revoked.load(Ordering::Relaxed) {
            return Some(Box::new(unsafe_guard_response(self.proof.id)));
        }
        let refusal = check_proofs_with(std::slice::from_ref(&self.proof), credentials, budget)
            .or_else(|| {
                BodyMatcher::for_receipt(credentials, budget)
                    .reflects(self.id.value.as_bytes(), true)
                    .then(|| Box::new(unsafe_guard_response(self.proof.id)))
            });
        if refusal.is_some() {
            self.id.revoked.store(true, Ordering::Relaxed);
        }
        refusal
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ConfirmationTarget<'a> {
    Explicit(&'a str),
    Acknowledged(&'a AcknowledgedId),
}

impl<'a> ConfirmationTarget<'a> {
    pub(crate) fn checked(self, evidence: &Evidence) -> Result<&'a str, Box<Error>> {
        match self {
            Self::Explicit(id) => Ok(id),
            Self::Acknowledged(id) => id.recheck(evidence),
        }
    }
}

#[derive(Default, serde::Deserialize)]
pub(crate) struct Acknowledgement<T> {
    #[serde(skip)]
    received: Option<Guarded<T>>,
}

impl<T: Output> Output for Acknowledgement<T> {
    const SCHEMA: Shape<'static> = T::SCHEMA;
    const RESPONSE_GUARD: Option<super::sender::ResponseGuard> = T::RESPONSE_GUARD;

    fn decode_response(
        operation: &Operation,
        response: &super::sender::Response,
    ) -> Result<Self, Box<Error>> {
        let value = T::decode_response(operation, response)?;
        let refused = || {
            Box::new(
                Error::new(ErrorClass::NotSettled).with_cause(unsafe_guard_response(operation.id)),
            )
        };
        let received = response.clean_receipt().ok_or_else(refused)?.guard(value)?;
        Ok(Self {
            received: Some(received),
        })
    }
}

impl<T> Acknowledgement<T> {
    pub(crate) fn into_id(
        self,
        select: impl FnOnce(&T) -> Option<&str>,
    ) -> Result<Option<(T, AcknowledgedId)>, Box<Error>> {
        let Some(Guarded {
            value,
            mut proofs,
            sources,
        }) = self.received
        else {
            return Ok(None);
        };
        if !sources.is_empty() {
            return Ok(None);
        }
        let Some((id, proof)) = select(&value).zip(proofs.pop()) else {
            return Ok(None);
        };
        let acknowledged = AcknowledgedId::new(id, proof)?;
        Ok(Some((value, acknowledged)))
    }
}

impl<T> Guarded<T> {
    pub(super) fn retain_classified(&self, evidence: &mut Evidence) -> Result<(), Box<Error>> {
        self.recheck(evidence)?;
        let checkpoint = evidence.guard_checkpoint();
        for proof in self.sources.receipts() {
            if !evidence.keep_carried(proof) {
                evidence.discard_guards_after(checkpoint);
                return Err(proof.refusal());
            }
        }
        Ok(())
    }

    pub(super) fn retain_receipt(
        proof: &RetainedReceipt,
        evidence: &mut Evidence,
    ) -> Result<(), Box<Error>> {
        retain_proofs(std::slice::from_ref(proof), evidence, true)
    }

    fn declared(value: T, proof: RetainedReceipt) -> Self {
        Self {
            value,
            proofs: Vec::new(),
            sources: SourceSet::one(proof),
        }
    }

    fn legacy(value: T, proofs: Vec<RetainedReceipt>) -> Self {
        Self {
            value,
            proofs,
            sources: SourceSet::default(),
        }
    }

    pub(crate) fn acknowledged_id(
        &self,
        select: impl FnOnce(&T) -> Option<&str>,
    ) -> Result<Option<AcknowledgedId>, Box<Error>> {
        let [proof] = self.proofs.as_slice() else {
            return Ok(None);
        };
        if !self.sources.is_empty() || proof.request.is_none() {
            return Ok(None);
        }
        select(&self.value)
            .map(|id| AcknowledgedId::new(id, proof.clone()))
            .transpose()
    }

    pub(crate) fn register_acknowledgement(
        &self,
        evidence: &mut Evidence,
        select: impl FnOnce(&T) -> Option<&str>,
    ) -> Result<(), Box<Error>> {
        let id = self
            .acknowledged_id(select)?
            .ok_or_else(|| Box::new(unsafe_guard_response("")))?;
        evidence.keep_acknowledgement(&id)
    }

    pub(crate) async fn read_preflight<E>(
        evidence: &mut Evidence,
        read: impl AsyncFnOnce(&mut Evidence) -> Result<T, E>,
        invalid: impl FnOnce(Box<Error>) -> E,
    ) -> Result<Self, E> {
        let checkpoint = evidence.guard_checkpoint();
        let scope = evidence.guard_reads();
        let result = read(evidence).await;
        drop(scope);
        match result {
            Ok(value) => Self::from_checkpoint(value, evidence, checkpoint).map_err(invalid),
            Err(error) => {
                let refusal = evidence.recheck_guards(evidence.credentials());
                evidence.discard_guards_after(checkpoint);
                Err(refusal.map_or(error, invalid))
            }
        }
    }

    fn retain_as(&self, evidence: &mut Evidence, carried: bool) -> Result<(), Box<Error>> {
        self.sources
            .is_empty()
            .then_some(())
            .ok_or_else(|| guard_refusal(""))?;
        retain_proofs(&self.proofs, evidence, carried)
    }

    pub(crate) fn retain(&self, evidence: &mut Evidence) -> Result<(), Box<Error>> {
        self.retain_as(evidence, false)
    }

    pub(super) fn answers(&self, target: super::absence::AbsenceRoute, ids: &[&str]) -> bool {
        self.sources.is_empty()
            && !self.proofs.is_empty()
            && self
                .proofs
                .iter()
                .all(|p| p.request().is_some_and(|r| r.decides(target, ids)))
    }

    pub(crate) fn retain_carried(&self, evidence: &mut Evidence) -> Result<(), Box<Error>> {
        self.retain_as(evidence, true)
    }

    pub(crate) fn latest(value: T, evidence: &Evidence) -> Result<Self, Box<Error>> {
        let proof = evidence
            .last_guard()
            .ok_or_else(|| Box::new(unsafe_guard_response("")))?;
        Ok(Self::legacy(value, vec![proof]))
    }

    pub(crate) fn latest_direct(
        value: T,
        evidence: &Evidence,
        id: &'static str,
    ) -> Result<Self, Box<Error>> {
        let proof = evidence
            .last_guard()
            .filter(|p| p.id == id && p.request.is_some())
            .ok_or_else(|| Box::new(unsafe_guard_response(id)))?;
        Ok(Self::legacy(value, vec![proof]))
    }

    pub(crate) fn from_checkpoint(
        value: T,
        evidence: &Evidence,
        checkpoint: usize,
    ) -> Result<Self, Box<Error>> {
        let proofs = evidence.guards_after(checkpoint);
        (!proofs.is_empty())
            .then(|| Self::legacy(value, proofs))
            .ok_or_else(|| Box::new(unsafe_guard_response("")))
    }

    pub(crate) fn with_proofs_of<U>(mut self, source: &Guarded<U>) -> Self {
        for proof in &source.proofs {
            if let Some(c) = self.proofs.iter_mut().find(|c| proof.same_receipt(c)) {
                c.merge_policies(proof);
            } else {
                self.proofs.push(proof.clone());
            }
        }
        self.sources.extend(&source.sources);
        self
    }

    pub(crate) fn into_checked(self, evidence: &Evidence) -> Result<T, Box<Error>> {
        self.recheck(evidence)?;
        Ok(self.value)
    }

    fn decision_budget(&self, creds: &super::evidence::SentCredentials) -> ScanBudget {
        ScanBudget::for_decision(
            self.input_bytes()
                .saturating_add(creds.receipt_work_bytes()),
        )
    }

    pub(crate) fn try_map<U>(
        self,
        evidence: &Evidence,
        map: impl FnOnce(T) -> Result<U, Box<Error>>,
    ) -> Result<Guarded<U>, Box<Error>> {
        let approval = self.approve(
            evidence.credentials(),
            &self.decision_budget(evidence.credentials()),
        )?;
        let value = approval
            .release(map(self.value))
            .ok_or_else(|| guard_refusal(""))??;
        Ok(Guarded {
            value,
            proofs: self.proofs,
            sources: self.sources,
        })
    }

    #[cfg(test)]
    pub(crate) fn checks(&self) -> usize {
        self.proofs.iter().map(|p| p.checks()).sum::<usize>() + self.sources.checks()
    }

    pub(crate) fn input_bytes(&self) -> usize {
        let legacy: usize = self
            .proofs
            .iter()
            .filter(|p| !self.sources.contains(p))
            .map(|p| p.input_bytes())
            .sum();
        legacy + self.sources.input_bytes().unwrap_or(0)
    }

    pub(crate) fn sources(&self) -> Result<&SourceSet, Box<Error>> {
        (self.proofs.is_empty() && !self.sources.is_empty())
            .then_some(&self.sources)
            .ok_or_else(|| guard_refusal(""))
    }

    fn approve(
        &self,
        credentials: &super::evidence::SentCredentials,
        budget: &ScanBudget,
    ) -> Result<SourceApproval, Box<Error>> {
        let approval = approve_sources(&self.sources, credentials, budget)?;
        check_proofs_with(&self.proofs, credentials, budget).map_or(Ok(approval), Err)
    }

    pub(crate) fn recheck_with(
        &self,
        credentials: &super::evidence::SentCredentials,
        budget: &ScanBudget,
    ) -> Result<&T, Box<Error>> {
        self.approve(credentials, budget)?
            .release(&self.value)
            .ok_or_else(|| guard_refusal(""))
    }

    pub(crate) fn recheck(&self, evidence: &Evidence) -> Result<&T, Box<Error>> {
        let creds = evidence.credentials();
        self.recheck_with(creds, &self.decision_budget(creds))
    }
}

impl Guarded<(f64, f64)> {
    pub(crate) fn price(
        evidence: &mut Evidence,
        quoted: f64,
        cap: f64,
    ) -> Result<Self, Box<Error>> {
        let proof = evidence
            .price_proof(DecisionPrice { quoted, cap })
            .ok_or_else(|| Box::new(unsafe_guard_response("pricing.GetQuote")))?;
        Ok(Self::legacy((quoted, cap), vec![proof]))
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "Used by paid write callers"))]
    pub(crate) fn price_from<T>(
        source: &Guarded<T>,
        evidence: &Evidence,
        quoted: f64,
        cap: f64,
    ) -> Result<Self, Box<Error>> {
        let invalid = || Box::new(unsafe_guard_response("pricing.GetQuote"));
        let mut receipts = source.sources().map_err(|_| invalid())?.receipts();
        let proof = match (receipts.next(), receipts.next()) {
            (Some(proof), None) => proof,
            _ => return Err(invalid()),
        };
        let creds = evidence.credentials();
        source.approve(creds, &source.decision_budget(creds))?;
        let pool = evidence.receipt_pool().ok_or_else(invalid)?;
        let priced = proof
            .with_price(&pool, DecisionPrice { quoted, cap })
            .ok_or_else(invalid)?;
        let guarded = Self::declared((quoted, cap), priced);
        guarded
            .approve(creds, &guarded.decision_budget(creds))?
            .release(guarded)
            .ok_or_else(invalid)
    }
}

macro_rules! guarded_poll {
    ($evidence:expr, $body:block) => {
        $crate::wire::product::guard::guarded_poll!($evidence, |poll| $body)
    };
    ($evidence:expr, |$poll:ident| $body:block) => {{
        let mut $poll = $evidence.poll_receipts();
        loop {
            $poll.advance();
            $body
        }
    }};
    ($evidence:expr, for $index:ident in $steps:expr, $body:block) => {{
        let mut poll = $evidence.poll_receipts();
        for $index in $steps {
            poll.advance();
            $body
        }
    }};
}

pub(crate) use guarded_poll;

#[cfg(test)]
mod tests {
    use std::path::Path;

    fn production_source(source: &str) -> String {
        use regex_lite::Regex;
        if !source.contains("#[cfg(test)]") {
            return source.to_owned();
        }
        let declaration = Regex::new(
            r"\A#\[cfg\(test\)\]\s*(?:#\[[^\n]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*[;{]",
        )
        .unwrap();
        let literal = Regex::new(r#"(?s)\A(?:"(?:\\.|[^"\\])*"|'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\r\n])')"#).unwrap();
        let mut output = String::with_capacity(source.len());
        let mut cursor = 0;
        while cursor < source.len() {
            let remaining = &source[cursor..];
            if remaining.starts_with("#[cfg(test)]")
                && let Some(module) = declaration.find(remaining)
            {
                let mut end = cursor + module.end();
                if module.as_str().ends_with('{') {
                    let mut depth = 1;
                    while depth != 0 {
                        let token = source_token(&source[end..], &literal);
                        match token {
                            "{" => depth += 1,
                            "}" => depth -= 1,
                            _ => {}
                        }
                        end += token.len();
                    }
                }
                output.extend(
                    source[cursor..end]
                        .chars()
                        .map(|character| if character == '\n' { '\n' } else { ' ' }),
                );
                cursor = end;
                continue;
            }
            let token = source_token(remaining, &literal);
            output.push_str(token);
            cursor += token.len();
        }
        output
    }

    fn source_token<'a>(source: &'a str, literal: &regex_lite::Regex) -> &'a str {
        if source.starts_with("//") {
            return source
                .split_once('\n')
                .map_or(source, |(comment, _)| comment);
        }
        if source.starts_with("/*") {
            let mut depth = 1;
            let mut end = 2;
            while depth != 0 {
                match source.as_bytes().get(end..end + 2) {
                    Some(b"/*") => {
                        depth += 1;
                        end += 2;
                    }
                    Some(b"*/") => {
                        depth -= 1;
                        end += 2;
                    }
                    Some(_) => end += 1,
                    None => panic!("unterminated source comment"),
                }
            }
            return &source[..end];
        }
        if let Some(raw) = source.strip_prefix('r') {
            let hashes = raw.bytes().take_while(|byte| *byte == b'#').count();
            if let Some(contents) = raw[hashes..].strip_prefix('"') {
                let closing = format!("\"{}", &raw[..hashes]);
                let end = contents
                    .find(&closing)
                    .expect("terminated raw source literal");
                return &source[..2 + hashes + end + closing.len()];
            }
        }
        if source.starts_with(['"', '\''])
            && let Some(value) = literal.find(source)
        {
            return value.as_str();
        }
        &source[..source
            .chars()
            .next()
            .expect("terminated source module")
            .len_utf8()]
    }

    #[test]
    fn scan_resumes_after_external_and_inline_test_modules() {
        let source = r###"
fn first() {}
#[cfg(test)]
mod external;
fn second() {}
#[cfg(test)]
#[allow(dead_code)]
mod inline {
    fn hidden() {
        let raw = r#"
}
"#;
        let quoted = "escaped \"} strike";
        let closing = '}';
        /* outer /* } */ } */
    }
}
fn third() {}
"###;
        let visible = production_source(source);
        for name in ["first", "second", "third"] {
            assert!(visible.contains(&format!("fn {name}()")));
        }
        for hidden in ["external", "inline", "hidden", "strike"] {
            assert!(!visible.contains(hidden));
        }
    }

    fn production_files(root: &Path, mut inspect: impl FnMut(&Path, &str)) {
        let mut files = vec![root.to_owned()];
        while let Some(file) = files.pop() {
            if file.is_dir() {
                files.extend(file.read_dir().unwrap().map(|entry| entry.unwrap().path()));
                continue;
            }
            let path = file.strip_prefix(root).unwrap();
            if file.extension().is_none_or(|ext| ext != "rs")
                || path.iter().any(|part| part == "tests")
                || path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with("tests.rs"))
            {
                continue;
            }
            let source = std::fs::read_to_string(&file).unwrap();
            inspect(path, &production_source(&source));
        }
    }

    #[test]
    fn project_discovery_paths_use_the_same_pre_retry_policy() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for (path, function, policy) in [
            (
                "discovery/mod.rs",
                "read_projects_with_evidence",
                "project_discovery: true",
            ),
            (
                "network/wire.rs",
                "exchange",
                "project_discovery: read.style == Style::BandwidthProject",
            ),
        ] {
            let source = production_source(&std::fs::read_to_string(root.join(path)).unwrap());
            assert!(
                definition(&source, function).is_some_and(|body| body.contains(policy)),
                "{path}"
            );
        }
    }

    #[test]
    fn screen_decisions_do_not_reject_only_reflected_responses() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let reflected_only = regex_lite::Regex::new(concat!(
            r"(?s)(?:==|!=)\s*(?:[\w:]+::)?Screen::Reflected\b",
            r"|Screen::Reflected\s*(?:==|!=|=>)",
            r"|matches!\s*\([^;]{0,160},\s*(?:[\w:]+::)?Screen::Reflected\s*\)",
        ))
        .unwrap();
        production_files(&root, |path, source| {
            if source.contains("Screen::Reflected") {
                assert!(!reflected_only.is_match(source), "{}", path.display());
            }
        });
    }

    #[test]
    fn typed_read_outcomes_require_a_current_decision_witness() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        production_files(&root, |path, source| {
            let path_name = path.to_str().unwrap();
            let factory = match path_name {
                "iam/writes.rs" => Some("decided_refusal"),
                "loadbalancer/deletes.rs" => Some("resource_in_use"),
                "compute/server_writes.rs" => Some("delete_output"),
                _ => None,
            };
            let mut rest = source.to_owned();
            if let Some(factory) = factory {
                let body = definition(source, factory).unwrap();
                assert!(body.contains("Decision<'_>"), "{path_name} {factory}");
                rest = rest.replacen(body, "", 1);
            }
            for marker in ["WriteError::ResourceInUse", "WriteError::PrivilegedChange"] {
                assert!(
                    !rest
                        .replace(&format!("Some(&{marker})"), "")
                        .contains(marker),
                    "{path_name} {marker}"
                );
            }
            assert!(
                !rest
                    .replace("pub struct DeleteServerOutput {", "")
                    .replace("public_fields!(DeleteServerOutput {", "")
                    .contains("DeleteServerOutput {"),
                "{path_name}"
            );
        });
    }

    fn definition<'a>(text: &'a str, name: &str) -> Option<&'a str> {
        let declaration = regex_lite::Regex::new(&format!(
            r"(?m)^([ \t]*)(?:pub(?:\([^)]*\))? )?(?:async )?fn {name}\b",
        ))
        .unwrap();
        let found = declaration.captures(text)?;
        let end = format!("\n{}}}", &found[1]);
        text[found.get(0)?.end()..]
            .split_once(&end)
            .map(|(body, _)| body)
    }

    fn uses_write_evidence(
        root: &Path,
        links: &[(&str, &str, &str)],
        file: &Path,
        body: &str,
        depth: usize,
    ) -> bool {
        if body.contains("Evidence::new()") {
            return false;
        }
        if body.contains("Evidence::for_write()") {
            return true;
        }
        depth > 0
            && links.iter().any(|(caller, call, callee)| {
                if file != Path::new(caller) || !body.contains(call) {
                    return false;
                }
                let name = call
                    .trim_end_matches('(')
                    .rsplit(['.', ':'])
                    .next()
                    .unwrap();
                let source =
                    production_source(&std::fs::read_to_string(root.join(callee)).unwrap());
                let body = definition(&source, name).unwrap_or_else(|| panic!("{callee} {name}"));
                uses_write_evidence(root, links, Path::new(callee), body, depth - 1)
            })
    }

    #[test]
    fn paid_price_decisions_keep_typed_proofs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for (path, helper) in [
            ("compute/server_writes.rs", "check_price"),
            ("loadbalancer/paid.rs", "guard_price"),
            ("volume/paid.rs", "check_price"),
        ] {
            let source = std::fs::read_to_string(root.join(path)).unwrap();
            assert!(
                definition(&source, helper).is_some_and(|body| {
                    body.contains("Guarded::price(") || body.contains("Guarded::price_from(")
                }),
                "{path} {helper}"
            );
        }
    }

    #[test]
    fn guard_decoders_use_canonical_field_names() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for (path, decoder, policy) in [
            (
                "wire/product/operation.rs",
                "execute_with_evidence",
                "has_case_variant",
            ),
            ("volume/mod.rs", "read_value", "decode(&document, names,"),
            ("volume/wire.rs", "entry", ".check(name, key)"),
            ("volume/wire.rs", "optional", "T::from_wire(raw, self.1)"),
            (
                "cdn/wire.rs",
                "call_with_policy",
                ".validate(text.as_bytes(), &ENVELOPE",
            ),
            ("cdn/reads.rs", "read_guard_detail", "FieldNames::Canonical"),
            (
                "cdn/reads.rs",
                "decode_web_detail",
                ".validate(text.as_bytes(), &STATE",
            ),
            (
                "globalloadbalancer/child/mod.rs",
                "decode_canonical",
                "validate_canonical_shape",
            ),
            (
                "globalloadbalancer/load_balancer_writes.rs",
                "load_balancer_detail",
                "validate_canonical_shape",
            ),
            (
                "loadbalancer/guard.rs",
                "canonical_json",
                "validate_canonical_shape",
            ),
            (
                "loadbalancer/wire.rs",
                "canonical_raw",
                "FieldNames::Canonical",
            ),
            ("loadbalancer/wire.rs", "field_raw", ".check(name, key)"),
            ("compute/wire.rs", "field", "has_case_variant"),
            (
                "quote/request/decode.rs",
                "quote_object",
                "exact(op, obj, AMOUNTS)",
            ),
        ] {
            let source = std::fs::read_to_string(root.join(path)).unwrap();
            assert!(
                definition(&source, decoder).is_some_and(|body| body.contains(policy)),
                "{path} {decoder}"
            );
        }
    }

    #[test]
    fn typed_role_survives_a_wire_name_without_identifier_metadata() {
        use super::Evidence;
        use crate::Secret;
        use crate::wire::product::response::Screen;

        #[derive(Debug)]
        struct Operands {
            destination_id: String,
        }
        impl super::super::output::PublicOutput for Operands {
            fn public_reflects(
                &self,
                scan: &super::super::output::FieldScan<'_>,
                identifier: bool,
            ) -> bool {
                scan.field(
                    &self.destination_id,
                    identifier,
                    "destination_id",
                    "DestinationID",
                )
            }
        }
        let body = br#"{"opaque":"pre6A6B6Cpost"}"#;
        let value = Operands {
            destination_id: "pre6A6B6Cpost".into(),
        };
        let mut evidence = Evidence::for_write();
        assert!(evidence.keep_guard_for_test("test", body));
        evidence.keep_decoded_operands("test", &value).unwrap();
        let before = super::Guarded::latest((), &evidence).unwrap();
        assert!(before.recheck(&evidence).is_ok());
        evidence.add_bearer(&Secret::new("jkl"));
        assert_eq!(evidence.peer_body_screen(body), Screen::Clean);
        assert!(before.recheck(&evidence).is_err());
        assert!(evidence.recheck_read_proofs().is_err());
    }

    #[test]
    fn depth_and_budget_exhaustion_are_indeterminate() {
        use super::{BodyMatcher, Evidence};
        use crate::Secret;
        use crate::wire::product::{evidence::SentCredentials, response::Screen};
        let credentials = SentCredentials::for_test(vec![Secret::new("toy-guard")]);
        let evidence = Evidence::from_credentials(&credentials);
        let deep = format!("{}0{}", "[".repeat(129), "]".repeat(129));
        assert_eq!(
            evidence.peer_body_screen(deep.as_bytes()),
            Screen::Indeterminate
        );
        assert_eq!(
            evidence.peer_body_screen(br#"{"safe":true}"#),
            Screen::Clean
        );
        assert_eq!(
            evidence.peer_body_screen(br#"{"value":"toy-guard"}"#),
            Screen::Reflected
        );
        let matcher = BodyMatcher::with_work(&credentials, 1);
        assert_eq!(matcher.scan(b"public text", false), Screen::Indeterminate);
    }

    #[test]
    fn mutation_confirmation_reads_reuse_guarded_write_evidence() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for (path, writer, reader) in [
            (
                "compute/server_writes.rs",
                "delete_server",
                ".get_volume_source(ctx, &volume_id, &mut evidence, &volume_sources)",
            ),
            (
                "compute/server_groups.rs",
                "update_server_group",
                ".group_detail::<()>(ctx, id, &mut evidence)",
            ),
            (
                "iam/groups.rs",
                "create_group",
                ".fetch_group(ctx, id, false, &mut evidence)",
            ),
            (
                "iam/groups.rs",
                "update_group",
                ".fetch_group(ctx, id, false, &mut evidence)",
            ),
        ] {
            let source = std::fs::read_to_string(root.join(path)).unwrap();
            let body = definition(&source, writer).unwrap();
            assert!(
                body.contains(reader) && !body.contains("Evidence::new()"),
                "{path} {writer}"
            );
        }
    }

    #[test]
    fn sdk_write_entry_points_use_guarded_preflight_evidence() {
        use regex_lite::Regex;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let writes = Regex::new(concat!(
            r"(?m)^([ \t]+)pub async fn (\$method|discard_after_delivery_failure|(?:",
            "attach|create|delete|detach|disable|enable|import|purge|reboot|rename|reset|resize|start|stop|tag|untag|update|ensure_synthetic|pause_check|put|recover_synthetic|renew_synthetic|resume_check|send_channel|set_notification|set_synthetic",
            r")_\w+)\(",
        )).unwrap();
        let owners = [
            ("cdn/writes.rs", ".write_evidence(", "cdn/writes.rs"),
            ("cdn/writes.rs", ".toggle(", "cdn/writes/settle.rs"),
            ("cdn/writes/settle.rs", ".write_evidence(", "cdn/writes.rs"),
            ("cdn/writes/update.rs", ".write_evidence(", "cdn/writes.rs"),
            (
                "compute/server_actions.rs",
                ".toggle(",
                "compute/server_actions.rs",
            ),
            (
                "dns/writes/mod.rs",
                "Workflow::start(",
                "dns/writes/workflow.rs",
            ),
            (
                "globalloadbalancer/child/create.rs",
                ".start_child(",
                "globalloadbalancer/child/mod.rs",
            ),
            (
                "globalloadbalancer/child/delete.rs",
                ".start_child(",
                "globalloadbalancer/child/mod.rs",
            ),
            (
                "globalloadbalancer/child/mod.rs",
                ".start_write(",
                "globalloadbalancer/write.rs",
            ),
            (
                "globalloadbalancer/load_balancer_writes.rs",
                ".start_write(",
                "globalloadbalancer/write.rs",
            ),
            ("iam/attachments.rs", ".write_evidence(", "iam/writes.rs"),
            ("iam/groups.rs", ".write_evidence(", "iam/writes.rs"),
            ("iam/policy_writes.rs", ".write_evidence(", "iam/writes.rs"),
            (
                "iam/service_account_writes.rs",
                ".write_evidence(",
                "iam/writes.rs",
            ),
            ("iam/user_mfa.rs", ".change_user_mfa(", "iam/user_mfa.rs"),
            ("iam/user_mfa.rs", ".write_evidence(", "iam/writes.rs"),
            ("iam/user_writes.rs", ".write_evidence(", "iam/writes.rs"),
            (
                "loadbalancer/certificate_import.rs",
                ".order_evidence(",
                "loadbalancer/quotes.rs",
            ),
            (
                "loadbalancer/child_deletes.rs",
                ".delete_child(",
                "loadbalancer/child_deletes.rs",
            ),
            (
                "loadbalancer/listener_writes.rs",
                "ChildWriter::new(",
                "loadbalancer/child_writes.rs",
            ),
            (
                "loadbalancer/member_writes.rs",
                ".change_members(",
                "loadbalancer/member_writes.rs",
            ),
            (
                "loadbalancer/member_writes.rs",
                "ChildWriter::new(",
                "loadbalancer/child_writes.rs",
            ),
            (
                "loadbalancer/paid.rs",
                ".order_evidence(",
                "loadbalancer/quotes.rs",
            ),
            (
                "loadbalancer/policy_writes.rs",
                "ChildWriter::new(",
                "loadbalancer/child_writes.rs",
            ),
            (
                "loadbalancer/pool_writes.rs",
                "ChildWriter::new(",
                "loadbalancer/child_writes.rs",
            ),
            (
                "monitor/channel_writes.rs",
                ".write_evidence(",
                "monitor/mutation.rs",
            ),
            (
                "monitor/check_writes.rs",
                ".write_evidence(",
                "monitor/mutation.rs",
            ),
            (
                "monitor/check_writes/toggle.rs",
                ".toggle_check(",
                "monitor/check_writes/toggle.rs",
            ),
            (
                "monitor/check_writes/toggle.rs",
                ".write_evidence(",
                "monitor/mutation.rs",
            ),
            (
                "monitor/log_alarm_writes.rs",
                ".write_evidence(",
                "monitor/mutation.rs",
            ),
            (
                "monitor/log_project_writes.rs",
                ".write_evidence(",
                "monitor/mutation.rs",
            ),
            (
                "monitor/quota/writes/lifecycle.rs",
                ".quota_lifecycle(",
                "monitor/quota/writes/lifecycle.rs",
            ),
            (
                "monitor/quota/writes/notification.rs",
                ".write_evidence(",
                "monitor/mutation.rs",
            ),
            (
                "monitor/quota/writes/synthetic.rs",
                ".run_synthetic(",
                "monitor/quota/writes/synthetic.rs",
            ),
            (
                "storage/auto_renew_write.rs",
                ".set_renewal(",
                "storage/auto_renew_write.rs",
            ),
            (
                "storage/auto_renew_write.rs",
                ".write_evidence(",
                "storage/key_writes.rs",
            ),
            (
                "storage/key_writes.rs",
                ".write_evidence(",
                "storage/key_writes.rs",
            ),
            (
                "storage/project_writes.rs",
                ".write_evidence(",
                "storage/key_writes.rs",
            ),
            (
                "storage/key_delivery.rs",
                ".delivery_evidence(",
                "storage/key_delivery.rs",
            ),
            (
                "storage/key_delivery.rs",
                ".write_evidence(",
                "storage/key_writes.rs",
            ),
            ("tagging/writes.rs", ".replace_tag(", "tagging/writes.rs"),
            ("vks/create.rs", ".create_cluster_inner(", "vks/create.rs"),
            ("vks/delete.rs", ".delete_cluster_inner(", "vks/delete.rs"),
            (
                "volume/attachment.rs",
                ".change_attachment(",
                "volume/attachment.rs",
            ),
            (
                "storage/buckets/settings.rs",
                ".write_evidence(",
                "storage/key_writes.rs",
            ),
            (
                "storage/buckets/writes.rs",
                ".write_evidence(",
                "storage/key_writes.rs",
            ),
        ];
        let mut checked = 0;
        production_files(&root, |relative, text| {
            if !text.contains("pub async fn ") {
                return;
            }
            for entry in writes.captures_iter(text) {
                let from = entry.get(0).unwrap().end();
                let end = format!("\n{}}}", &entry[1]);
                let body = text[from..].split_once(&end).unwrap().0;
                if &entry[2] == "$method" && relative == Path::new("loadbalancer/mod.rs") {
                    assert!(body.contains("let read = Read") && body.contains("self.read("));
                    continue;
                }
                let preflight = uses_write_evidence(&root, &owners, relative, body, 8);
                let billing_without_reads = matches!(
                    relative.to_str(),
                    Some("billing/budget_writes.rs" | "billing/threshold_writes.rs")
                ) && (body.contains(".write(")
                    || body.contains(".write::<"))
                    && ![".read(", ".get_", ".list_", "Evidence::new()"]
                        .iter()
                        .any(|call| body.contains(call));
                let signed_s3_without_product_preflight = relative
                    == Path::new("storage/object/writes.rs")
                    && match &entry[2] {
                        "delete_object" => {
                            body.contains("self.send_empty(") || body.contains(".send_empty(")
                        }
                        "put_object" => body.contains(".sender") && body.contains(".upload("),
                        _ => false,
                    };
                let cleanup_without_reads = relative == Path::new("compute/ssh_keys.rs")
                    && &entry[2] == "discard_after_delivery_failure"
                    && body.contains(".delete_key(")
                    && body.matches(".await").count() == 1;
                assert!(
                    preflight
                        || billing_without_reads
                        || cleanup_without_reads
                        || signed_s3_without_product_preflight,
                    "{} {}",
                    relative.display(),
                    &entry[2]
                );
                checked += 1;
            }
        });
        assert!(checked >= 75);
    }

    #[test]
    fn settlement_loops_use_shared_guarded_polling() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let ordinary_loop =
            regex_lite::Regex::new(r"(?m)^\s*(?:let [^=\n]+ = )?(?:loop|while)\b.*\{").unwrap();
        for (path, count) in [
            ("cdn/writes/settle.rs", 2),
            ("compute/mutation.rs", 1),
            ("containerregistry/repository_writes.rs", 1),
            ("database/write.rs", 1),
            ("dns/writes/workflow.rs", 1),
            ("globalloadbalancer/child/create.rs", 2),
            ("globalloadbalancer/child/delete.rs", 1),
            ("globalloadbalancer/load_balancer_writes.rs", 2),
            ("loadbalancer/child_deletes.rs", 2),
            ("loadbalancer/child_writes.rs", 2),
            ("loadbalancer/deletes.rs", 1),
            ("loadbalancer/member_writes.rs", 1),
            ("loadbalancer/paid.rs", 1),
            ("loadbalancer/paid/settlement.rs", 1),
            ("storage/auto_renew_write.rs", 1),
            ("storage/buckets/writes.rs", 1),
            ("vks/write.rs", 1),
            ("volume/write.rs", 1),
        ] {
            let source = std::fs::read_to_string(root.join(path)).unwrap();
            let source = production_source(&source);
            assert_eq!(source.matches("guarded_poll!(").count(), count, "{path}");
            assert!(!ordinary_loop.is_match(&source), "{path}");
        }
        for path in ["listener_writes.rs", "pool_writes.rs", "policy_writes.rs"] {
            let source = std::fs::read_to_string(root.join("loadbalancer").join(path)).unwrap();
            assert_eq!(source.matches(".settle_child(").count(), 1, "{path}");
            assert!(!ordinary_loop.is_match(&source), "{path}");
        }
    }

    #[test]
    fn guarded_poll_retires_superseded_receipts_on_every_exit() {
        use super::Evidence;

        fn run(evidence: &mut Evidence, exit: &str) -> Result<(), ()> {
            if exit == "for" {
                guarded_poll!(evidence, for step in [0, 1], {
                    assert!(evidence.keep_guard_for_test(if step == 0 { "old" } else { "new" }, b"{}"));
                });
            } else {
                let mut step = 0;
                guarded_poll!(evidence, {
                    assert!(
                        evidence.keep_guard_for_test(if step == 0 { "old" } else { "new" }, b"{}")
                    );
                    if step == 1 {
                        match exit {
                            "return" => return Ok(()),
                            "error" => Err(())?,
                            _ => break,
                        }
                    }
                    step += 1;
                });
            }
            Ok(())
        }

        for exit in ["for", "return", "error", "break"] {
            let mut evidence = Evidence::new();
            assert!(evidence.keep_guard_for_test("preflight", b"{}"));
            assert_eq!(run(&mut evidence, exit).is_err(), exit == "error");
            let remaining = evidence.guards_after(0);
            assert_eq!(remaining.len(), 2, "{exit}");
            assert_eq!(remaining[0].id, "preflight", "{exit}");
            assert_eq!(remaining[1].id, "new", "{exit}");
        }
    }

    #[tokio::test]
    async fn price_from_mints_fresh_receipt_without_mutating_source() {
        use super::{CleanReceipt, Evidence, Guarded, ReceiptClass, ReceiptPolicy};
        use crate::wire::product::{
            absence::{ClassifiedMode, RequestIdentity},
            exit,
            response::Screen,
        };

        exit::scope(async {
            let mut evidence = Evidence::new();
            evidence.add_bearer(&crate::Secret::new("toy-guard-early"));
            let target = url::Url::parse("https://example.invalid/v1/price").unwrap();
            let capture = |evidence: &Evidence, body: &[u8]| {
                let request = RequestIdentity::new(
                    ("pricing.GetQuote", "v1/price"),
                    &http::Method::POST,
                    (&target, &[], false),
                    &target,
                    ClassifiedMode::Json,
                );
                CleanReceipt::new(
                    body,
                    Screen::Clean.clean().unwrap(),
                    request,
                    ReceiptPolicy::All,
                )
                .guard_source((), ReceiptClass::Ordinary, evidence)
                .unwrap()
            };
            let first = capture(&evidence, br#"{"optimumPrice":100}"#);
            let second = capture(&evidence, br#"{"optimumPrice":200}"#);
            let combined = first.clone().with_proofs_of(&second);
            assert!(Guarded::price_from(&combined, &evidence, 100.0, 200.0).is_err());

            let mut full = Evidence::new();
            full.add_bearer(&crate::Secret::new("toy-guard-early"));
            full.add_operation_password(&crate::Secret::new("456789"));
            first.recheck(&full).unwrap();

            assert!(Guarded::price_from(&first, &full, 100.0, 456_789.0).is_err());

            let reflected = Guarded::price_from(&first, &evidence, 100.0, 456_789.0).unwrap();
            assert!(reflected.recheck(&full).is_err());

            let first_price = Guarded::price_from(&first, &evidence, 100.0, 250.0).unwrap();
            let second_price = Guarded::price_from(&first, &evidence, 100.0, 350.0).unwrap();
            assert!(evidence.guards_after(0).is_empty());
            assert!(Guarded::price_from(&first_price, &evidence, 100.0, 350.0).is_err());
            assert_eq!(first_price.recheck(&evidence).unwrap(), &(100.0, 250.0));
            assert_eq!(second_price.recheck(&evidence).unwrap(), &(100.0, 350.0));

            evidence.add_bearer(&crate::Secret::new("250.00"));
            assert!(first_price.recheck(&evidence).is_err());
            assert!(first.recheck(&evidence).is_ok());
            assert_eq!(second_price.recheck(&evidence).unwrap(), &(100.0, 350.0));
        })
        .await;
    }
}

#[cfg(test)]
pub(crate) mod receipt_test_counts {
    use std::cell::Cell;
    thread_local! {
        pub(in crate::wire::product) static MASK: Cell<usize> = const { Cell::new(0) };
        pub(in crate::wire::product) static COPY: Cell<usize> = const { Cell::new(0) };
        pub(in crate::wire::product) static LEGACY_SETUP: Cell<usize> = const { Cell::new(0) };
        pub(in crate::wire::product) static DECLARED_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
    }
}
