use super::*;
use http::Method;

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    async fn get_instance_source_decision<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        options: Options<'_>,
        source: &dyn crate::wire::product::sender::BearerSource,
    ) -> Result<Guarded<Instance>, Failure<O>> {
        if !valid_id(id) {
            return Err(failure(invalid_input()));
        }
        let operation = read_operation(
            "database.GetDatabaseInstance",
            "vdb-relational/v1/database-instances/id/{}",
        );
        let base = self
            .session
            .endpoints()
            .database
            .as_ref()
            .filter(|_| self.supported_region)
            .ok_or_else(|| failure(Error::new(ErrorClass::InvalidConfig)))?;
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| failure(*error))?;
        let options = Options {
            path_ids: PathIds::WithUnderscore,
            ..options
        };
        let (_, envelope) = operation::execute_with_evidence::<SourcedEnvelope<Instance>>(
            runtime,
            base,
            &operation,
            &options,
            &[id],
            &[],
            source,
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .map_err(|error| {
            let (error, _, dispatch) = error.into_parts();
            let error = wire::safe_error(&operation, error)
                .screen_api(&|text| evidence.text_reflects(text));
            Failure::new(error, None, dispatch)
        })?;
        envelope
            .guarded
            .ok_or_else(|| failure(operation::unsafe_guard_response(operation.id)))?
            .try_map(evidence, |instance| {
                if instance.id != id {
                    return Err(Box::new(wire::invalid_response(&operation)));
                }
                Ok(instance)
            })
            .map_err(|error| failure(*error))
    }

    pub(super) async fn decision_poll(
        &self,
        ctx: &RequestContext,
        id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(Result<Guarded<Instance>, Failure<()>>, SourceSet), Box<Error>> {
        let route = crate::wire::product::decision::Route {
            operation: "GetDatabaseInstance",
            method: Method::GET,
            template: "vdb-relational/v1/database-instances/id/{}",
            product: "database",
            probe_project: false,
            recovery: true,
        };
        let exchange = crate::wire::product::decision::Exchange::new(
            &self.session,
            ctx,
            route,
            None,
            sources,
        )?;
        loop {
            let attempt = async {
                let verified = exchange.verify(evidence).await?;
                let result = self
                    .get_instance_source_decision::<()>(
                        ctx,
                        id,
                        evidence,
                        verified.options(),
                        verified.source(),
                    )
                    .await;
                Ok::<_, Box<Error>>((result, verified.identity_sources().clone()))
            }
            .await;
            match attempt {
                Ok((Err(_), _)) if exchange.restart() => continue,
                Err(_) if exchange.restart() => continue,
                other => break other,
            }
        }
    }
}
