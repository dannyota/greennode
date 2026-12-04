use super::*;

pub(in crate::wire::product) fn record_cached_projection(
    request: Option<&crate::wire::product::absence::RequestIdentity>,
    value: &impl serde::Serialize,
) {
    let Some(producer) =
        request.and_then(crate::wire::product::absence::RequestIdentity::flow_producer)
    else {
        return;
    };
    let body = Zeroizing::new(serde_json::to_vec(value).expect("cached projection must serialize"));
    let raw: &RawValue = serde_json::from_slice(&body).expect("cached projection must be JSON");
    let mut fields = BTreeSet::new();
    producer.collect(
        raw,
        &Shape::Any,
        request_roles::FlowRole::ordinary("value"),
        &mut fields,
        0,
    );
    let scalar_values = RefCell::new(BTreeSet::new());
    let mut slot = Zeroizing::new(String::new());
    check_json(
        raw,
        &mut slot,
        &|_, value| {
            let mut values = scalar_values.borrow_mut();
            values.insert(value.exact());
            if let Some(decimal) = value.decimal(false) {
                values.insert(decimal);
            }
            assert!(
                values.len() <= MAX_FIELDS,
                "flow check response operand limit exceeded"
            );
            Ok(())
        },
        0,
    )
    .expect("cached projection traversal is infallible");
    let original = {
        let disposition = producer.disposition.lock().expect("flow disposition lock");
        match &*disposition {
            Disposition::Decoded { fields, .. } => fields.clone(),
            _ => return,
        }
    };
    let scalar_values = scalar_values.into_inner();
    fields.extend(
        original
            .iter()
            .copied()
            .filter(|(value, _)| scalar_values.contains(value)),
    );
    LEDGER.with(|ledger| {
        let mut ledger = ledger.borrow_mut();
        let id = identity(producer);
        if !ledger.producers.contains_key(&id) {
            ledger.register(producer, 0);
            ledger.cached_fields.insert(id, BTreeSet::new());
        } else {
            ledger.cached_fields.entry(id).or_insert(original);
        }
        let cached = ledger
            .cached_fields
            .get_mut(&id)
            .expect("cached producer registered");
        let before = cached.len();
        cached.extend(fields);
        let added = cached.len() - before;
        ledger.charge(added);
    });
}

pub(in crate::wire::product) fn record_projection(
    request: Option<&crate::wire::product::absence::RequestIdentity>,
    value: &impl serde::Serialize,
) {
    if let Some(request) = request {
        let body = Zeroizing::new(
            serde_json::to_vec(value).expect("accepted response projection must serialize"),
        );
        request.record_projection(body);
    }
}

pub(in crate::wire::product) fn record_acknowledgement(
    request: Option<&crate::wire::product::absence::RequestIdentity>,
    id: &str,
) {
    if let Some(producer) =
        request.and_then(crate::wire::product::absence::RequestIdentity::flow_producer)
    {
        producer.record_identifier(id, "acknowledged ID");
    }
}
