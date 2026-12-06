use super::*;

crate::error::debug_record!(Permissions unit);

impl PublicOutput for Permissions {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.0.public_reflects(scan, identifier)
    }
}
crate::error::debug_record!(Repositories unit);

impl PublicOutput for Repositories {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.data.public_reflects(scan, identifier)
            || self.list_data.public_reflects(scan, identifier)
            || self.page.public_reflects(scan, identifier)
            || self.page_size.public_reflects(scan, identifier)
            || self.total_page.public_reflects(scan, identifier)
            || self.total_item.public_reflects(scan, identifier)
    }
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
pub(super) struct SourceResponse<T> {
    #[serde(skip_deserializing)]
    proof: Option<Guarded<T>>,
}

impl<T: Output + Serialize + PublicOutput> Output for SourceResponse<T> {
    const SCHEMA: Shape<'static> = T::SCHEMA;

    fn decode_response(op: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        response.classify(op.id, op.success, (true, op.sensitive, op.retry), false)?;
        if response.clean_receipt().is_none() {
            return Err(Box::new(operation::unsafe_guard_response(op.id)));
        }
        let evidence = Evidence::from_credentials(&response.credentials);
        let proof = response.decode_source(&evidence, |_| T::decode_response(op, response))?;
        Ok(Self { proof: Some(proof) })
    }
}

impl<T> SourceResponse<T> {
    #[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
    pub(super) fn into_source<O>(self, id: &'static str) -> Result<Guarded<T>, Failure<O>> {
        self.proof
            .ok_or_else(|| failure(operation::unsafe_guard_response(id)))
    }
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl Client {
    pub(super) async fn read_source<T: Output + Serialize + PublicOutput, O>(
        &self,
        ctx: &RequestContext,
        operation: &Operation,
        (path, query): (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        options: Options<'_>,
    ) -> Result<Guarded<T>, Failure<O>> {
        let operation = operation::GuardOperation::new(operation.clone());
        let response: SourceResponse<T> = self
            .request_with_options(
                ctx,
                &operation,
                path,
                query,
                (bytes::Bytes::new(), options),
                evidence,
            )
            .await?;
        response.into_source(operation.id)
    }

    pub(super) fn fallback_sources(
        &self,
        error: &Error,
        operation: &Operation,
        id: &str,
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        let Some(classified) = error.classified_source()? else {
            return Ok(None);
        };
        let Some(status) = status(error).and_then(|status| StatusCode::from_u16(status).ok())
        else {
            return Ok(None);
        };
        if !status.is_server_error() {
            return Ok(None);
        }
        let Some(base) = self.session.endpoints().container_registry.as_ref() else {
            return Ok(None);
        };
        let Some((prefix, suffix)) = operation.template.split_once("{}") else {
            return Ok(None);
        };
        let Some(target) = base
            .route(&format!("{prefix}{id}{suffix}"), &[])
            .ok()
            .and_then(|route| url::Url::parse(&route).ok())
        else {
            return Ok(None);
        };
        let Some(receipt) = classified.for_target(
            status,
            operation.id,
            operation.method.as_str(),
            operation.template,
            &target,
        ) else {
            return Ok(None);
        };
        Ok(Some(receipt.sources()?.clone()))
    }
}

pub(super) fn classify_fallback(
    op: &Operation,
    response: &Response,
) -> Result<Option<Box<Error>>, Box<Error>> {
    if !matches!(op.id, GET_REPOSITORY | DELETE_USER) || !response.status.is_server_error() {
        return Ok(None);
    }
    let evidence = Evidence::from_credentials(&response.credentials);
    let Some(error) = response
        .classify_with_source(
            op.id,
            op.success,
            (true, op.sensitive, op.retry),
            &[response.status],
            &evidence,
        )
        .err()
    else {
        return Ok(None);
    };
    match error.classified_source() {
        Ok(Some(_)) => Ok(Some(error)),
        Ok(None) => Ok(None),
        Err(crate::error::terminal::Refused) => Err(Box::new((*error).into_terminal())),
    }
}

pub(super) fn source_options(sources: &SourceSet) -> Options<'_> {
    Options::with_sources(sources)
}
