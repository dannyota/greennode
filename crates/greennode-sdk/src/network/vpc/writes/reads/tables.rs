use super::*;

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl<'a> Write<'a> {
    pub(in crate::network::vpc::writes) async fn table(
        &mut self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<RouteTable, Error> {
        let sources = self.request_sources();
        let acknowledged = self.acknowledged.as_ref();
        let attempt =
            |credentials: &SentCredentials| acknowledgement_refusal(acknowledged, credentials);
        let (client, evidence) = (self.client, self.reads.evidence_mut());
        let project = client
            .inventory_project_with_binding(
                ctx,
                &[id],
                evidence,
                self.locked.as_ref().map(|locked| locked.project()),
            )
            .await?;
        let response = client
            .route_inventory_response_with_gate(
                ctx,
                client.vserver_inventory_base()?,
                ROUTE_TABLE,
                Selection {
                    path: &[&project, id],
                    query: &[],
                    options: Options {
                        target_lock: self
                            .locked
                            .as_ref()
                            .filter(|locked| locked.target_read == ROUTE_TABLE.id)
                            .map(|locked| locked.lock.as_ref()),
                        attempt_check: Some(AttemptCheck(&attempt)),
                        ..Options::with_sources(&sources)
                    },
                },
                evidence,
                self.locked.as_ref().map(|locked| {
                    locked.lock.as_ref() as &dyn crate::wire::product::decision::Gate
                }),
            )
            .await?;
        let (row, proof) = bind_response(
            &response,
            ROUTE_TABLE.id,
            ReceiptClass::Ordinary,
            evidence,
            |body| {
                let text = go_json(body);
                ROUTE_TABLE.fields(&text, evidence)?;
                let parse = || {
                    let (data, fields) = nested(&text, &["routes"], TABLE)?;
                    nested_items(&fields, "routes", |raw| exact(raw, ROUTE).map(drop))?;
                    let table: RouteTable = decode(data)?;
                    if table.uuid != id || table.status.is_empty() {
                        return Err(());
                    }
                    Ok(table)
                };
                let row = crate::model::wire::decode_guarded(parse)
                    .map_err(|()| ROUTE_TABLE.incomplete(evidence))?;
                screen_value(&row, evidence).map_err(|()| ROUTE_TABLE.incomplete(evidence))?;
                Ok(row)
            },
        )?;
        self.keep_sources(&proof);
        self.check_proofs()?;
        Ok(row)
    }
}
