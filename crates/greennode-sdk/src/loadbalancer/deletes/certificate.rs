use super::*;

pub(in crate::loadbalancer) fn certificate_failure_rule()
-> Option<crate::wire::product::options::FailureRule> {
    crate::wire::product::options::FailureRule::range(
        StatusCode::BAD_REQUEST,
        StatusCode::from_u16(599).ok()?,
        true,
    )
}

pub(in crate::loadbalancer) fn preserve_certificate_failure(
    error: Error,
    status: StatusCode,
) -> Error {
    if !error.receipt_refused() {
        return error;
    }
    let api = error
        .chain()
        .filter_map(Error::api_error)
        .find(|api| api.observed_status() == Some(status.as_u16()))
        .cloned();
    match api {
        Some(api) => Error::from_api(api)
            .preserve_http_identity(&error)
            .with_cause(error),
        None => error,
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Deletes an unused certificate and requires a complete HTTP 204 response.
    pub async fn delete_certificate(
        &self,
        ctx: &RequestContext,
        input: DeleteCertificateInput,
    ) -> Result<DeleteCertificateOutput, Failure<DeleteCertificateOutput>> {
        crate::wire::product::exit::finish!("loadbalancer.DeleteCertificate", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session
                .record_origin_input(&input, Some(&DeleteCertificateInput::default()));
            let id = input.certificate_id.as_str();
            validate_ids(DELETE_CERT, &[("CertificateID", id)], PathIds::Strict)
                .map_err(|error| not_sent(*error))?;
            let mut evidence = Evidence::for_write();
            let (project, project_sources) = self
                .session
                .require_project_id_with_sources(ctx, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let base = self
                .session
                .endpoints()
                .vlb
                .as_ref()
                .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
            let read_target = operation::RequestTarget::new(
                base,
                GET_CERT,
                Method::GET,
                CERT_ROUTE,
                &[&project, id],
                &[],
            )
            .map_err(|error| not_sent(*error))?;
            let delete_target = operation::RequestTarget::new(
                base,
                DELETE_CERT,
                Method::DELETE,
                CERT_ROUTE,
                &[&project, id],
                &[],
            )
            .map_err(|error| not_sent(*error))?;
            let cert_sources = match self
                .check_certificate(ctx, id, &project_sources, &mut evidence)
                .await
            {
                Ok(sources) => sources,
                Err(error) => {
                    let error = if error.detail::<WriteError>().is_some() {
                        *error
                    } else {
                        self.certificate_not_found(
                            ctx,
                            id,
                            *error,
                            WriteDispatch::NotSent,
                            (&read_target, &project_sources),
                            &mut evidence,
                        )
                        .await
                    };
                    return Err(not_sent(error));
                }
            };
            let result = self
                .send_delete::<()>(
                    ctx,
                    DELETE_CERT,
                    CERT_ROUTE,
                    id,
                    &[StatusCode::NO_CONTENT],
                    &cert_sources,
                    &mut evidence,
                )
                .await;
            let Err(failure) = result else {
                return Ok(DeleteCertificateOutput {});
            };
            let (error, _, dispatch) = failure.into_parts();
            if error.detail::<WriteError>() == Some(&WriteError::ResourceInUse) {
                let mut detail = format!(
                    "loadbalancer: certificate in use: {DELETE_CERT}: certificate {}",
                    safe_text(id, &evidence),
                );
                if let Some(api) = error.api_error() {
                    use std::fmt::Write as _;
                    let _ = write!(detail, ": {}", api.go_text());
                }
                let error = local(ErrorClass::Api, &detail, &evidence).with_cause(error);
                return Err(Failure::new(error, None, dispatch));
            }
            let error = self
                .certificate_not_found(
                    ctx,
                    id,
                    error,
                    dispatch,
                    (&delete_target, &cert_sources),
                    &mut evidence,
                )
                .await;
            Err(Failure::new(error, None, dispatch))
        })
    }

    pub(super) async fn check_certificate(
        &self,
        ctx: &RequestContext,
        id: &str,
        prerequisites: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<SourceSet, Box<Error>> {
        let read = Read {
            id: GET_CERT,
            route: CERT_ROUTE,
        };
        let guarded = self
            .read_guard(
                ctx,
                super::super::wire::GuardRead(&read),
                &[("CertificateID", id)],
                &[],
                prerequisites,
                evidence,
                |text, evidence| {
                    let cert: Certificate = super::super::guard::parse(
                        &read,
                        text,
                        &super::super::guard::CERTIFICATE,
                        evidence,
                    )?;
                    let fields = Envelope::parse(text, &read, evidence)?;
                    if cert.uuid != id || fields.canonical_raw(&read, evidence, "inUse")? == "null"
                    {
                        return Err(read.decode_error(evidence, DecodeError::InvalidShape));
                    }
                    screen_input(evidence, [&*cert.uuid])?;
                    Ok(cert)
                },
            )
            .await?;
        let mut sources = prerequisites.clone();
        sources.extend(guarded.sources()?);
        let cert = guarded.into_checked(evidence)?;
        if cert.in_use {
            let message =
                format!("loadbalancer: certificate in use: {DELETE_CERT}: certificate is in use");
            return Err(Box::new(decide_with_sources(
                evidence,
                &sources,
                |decision| resource_in_use(decision, local(ErrorClass::Api, &message, evidence)),
            )?));
        }
        Ok(sources)
    }

    pub(super) async fn certificate_not_found(
        &self,
        ctx: &RequestContext,
        id: &str,
        error: Error,
        dispatch: WriteDispatch,
        (target, prerequisites): (&operation::RequestTarget, &SourceSet),
        evidence: &mut Evidence,
    ) -> Error {
        use crate::wire::product::operation::{RefusedGuard, TerminalGuardRedirect};
        let mut error = error;
        let unresolved_404 = crate::wire::product::absence::is_not_found_diagnostic(&error);
        let fixed_reconciliation = if error.receipt_refused() {
            if !unresolved_404
                || TerminalGuardRedirect::is_in(&error)
                || error.has_class(ErrorClass::InvalidInput)
                || error.has_identity(ErrorClass::Cancelled)
                || error.has_identity(ErrorClass::DeadlineExceeded)
            {
                return evidence.screen_error(error.into_terminal());
            }
            if dispatch == WriteDispatch::MayHaveBeenSent {
                error = error.into_terminal();
                true
            } else {
                return evidence.screen_error(
                    crate::wire::product::operation::unsafe_guard_response(GET_CERT)
                        .with_cause(error.into_terminal()),
                );
            }
        } else {
            false
        };
        if crate::confirms_absence(&error, DELETE_CERT, "DELETE", CERT_ROUTE)
            || crate::confirms_absence(&error, GET_CERT, "GET", CERT_ROUTE)
            || TerminalGuardRedirect::is_in(&error)
            || error.has_class(ErrorClass::InvalidInput)
        {
            return evidence.screen_error(error);
        }
        let reconciliation = if fixed_reconciliation {
            Some(SourceSet::default())
        } else {
            match error.no_response_allows(target, ctx, self.session.clock()) {
                Ok(true) => Some(SourceSet::default()),
                Ok(false) => {
                    let status = error
                        .api_error()
                        .and_then(crate::ApiError::observed_response_status)
                        .and_then(|status| StatusCode::from_u16(status).ok());
                    match status {
                        Some(status) => {
                            match error.declared_failure_sources(status, target, |_| true) {
                                Ok(sources) => sources,
                                Err(refusal) => {
                                    return evidence.screen_error(*refusal.into_error(error));
                                }
                            }
                        }
                        None => None,
                    }
                }
                Err(refusal) => return evidence.screen_error(*refusal.into_error(error)),
            }
        };
        if !(unresolved_404 || reconciliation.is_some()) {
            return evidence.screen_error(error);
        }
        let mut trigger = prerequisites.clone();
        if let Some(reconciliation) = reconciliation {
            trigger.extend(&reconciliation);
        }
        let inventory = self.certificate_absent(ctx, id, &trigger, evidence).await;
        let terminal = inventory
            .as_ref()
            .is_err_and(|error| TerminalGuardRedirect::is_in(error));
        if let Ok(Some(list_sources)) = inventory {
            let mut decision = trigger;
            decision.extend(&list_sources);
            if decide_with_sources(evidence, &decision, |_| ()).is_ok() {
                let message = format!("vngcloud: resource not found: {DELETE_CERT}: certificate");
                return Error::new(ErrorClass::NotFound)
                    .with_detail(RecoveryAdvice::new(safe_text(&message, evidence)));
            }
            return evidence.screen_error(error);
        }
        if unresolved_404 {
            let class = if dispatch == WriteDispatch::MayHaveBeenSent {
                ErrorClass::NotSettled
            } else {
                ErrorClass::Api
            };
            let uncertain = local(
                class,
                "certificate absence could not be confirmed",
                evidence,
            );
            let uncertain = crate::wire::product::absence::keep_not_found_diagnostic(
                uncertain, &error, evidence,
            );
            return TerminalGuardRedirect::mark(uncertain, terminal);
        }
        let error = match inventory {
            Err(refusal)
                if refusal.detail::<RefusedGuard>().is_some()
                    && !refusal.has_identity(ErrorClass::InvalidInput) =>
            {
                *refusal
            }
            _ => error,
        };
        evidence.screen_error(TerminalGuardRedirect::mark(error, terminal))
    }

    async fn certificate_absent(
        &self,
        ctx: &RequestContext,
        id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<Option<SourceSet>, Box<Error>> {
        let read = Read {
            id: "loadbalancer.ListCertificates",
            route: "v2/{}/cas",
        };
        let query = page_query("", 0, DEFAULT_PAGE_SIZE);
        let query = query.each_ref().map(|(key, value)| (*key, value.as_str()));
        let guarded = self
            .read_guard(
                ctx,
                super::super::wire::GuardRead(&read),
                &[],
                &query,
                sources,
                evidence,
                |text, evidence| {
                    let envelope = Envelope::parse(text, &read, evidence)?;
                    let body = envelope.canonical_raw(&read, evidence, "listData")?;
                    let Some(rows): Option<Vec<Certificate>> = super::super::guard::parse(
                        &read,
                        body,
                        &crate::wire::strict_json::Shape::Array(&super::super::guard::CERTIFICATE),
                        evidence,
                    )?
                    else {
                        return Ok(None);
                    };
                    let page: i64 =
                        read.parse(envelope.canonical_raw(&read, evidence, "page")?, evidence)?;
                    let size: i64 = read.parse(
                        envelope.canonical_raw(&read, evidence, "pageSize")?,
                        evidence,
                    )?;
                    let total_pages = read.parse::<Option<i64>>(
                        envelope.canonical_raw(&read, evidence, "totalPage")?,
                        evidence,
                    )?;
                    let total_items = read.parse::<Option<i64>>(
                        envelope.canonical_raw(&read, evidence, "totalItem")?,
                        evidence,
                    )?;
                    let (Some(total_pages), Some(total_items)) = (total_pages, total_items) else {
                        return Ok(None);
                    };
                    let count = i64::try_from(rows.len()).unwrap_or(i64::MAX);
                    let mut seen = BTreeSet::new();
                    let absent = page == 1
                        && size >= DEFAULT_PAGE_SIZE
                        && matches!(total_pages, 0 | 1)
                        && count <= size
                        && total_items == count
                        && (total_pages == 1 || count == 0)
                        && rows.iter().all(|row| {
                            row.uuid != id
                                && PathIds::WithUnderscore.allows(&row.uuid)
                                && !evidence.text_reflects(&row.uuid)
                                && seen.insert(&row.uuid)
                        });
                    Ok(absent.then_some(rows))
                },
            )
            .await?;
        let list_sources = guarded.sources()?.clone();
        Ok(guarded.into_checked(evidence)?.map(|_| list_sources))
    }
}

#[cfg(test)]
mod receipt_refusal_tests {
    use super::*;
    use crate::wire::test_server::{Response, Server};
    use crate::{Config, ConfigOptions, EndpointOverrides, Secret};

    fn target(client: &Client) -> operation::RequestTarget {
        operation::RequestTarget::new(
            client.session.endpoints().vlb.as_ref().unwrap(),
            GET_CERT,
            Method::GET,
            CERT_ROUTE,
            &["proj-1", "cert-1"],
            &[],
        )
        .unwrap()
    }

    #[tokio::test]
    async fn cancellation_and_deadline_remain_unchanged_at_certificate_preflight() {
        let server = Server::start(vec![]);
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_project_id("proj-1".into())
                .with_static_token(Secret::new("toy-token"))
                .with_endpoint_overrides(EndpointOverrides {
                    vlb: Some(format!("{}/regional/", server.origin)),
                    ..EndpointOverrides::default()
                }),
        )
        .unwrap();
        let client = Client::new(&config);
        for class in [ErrorClass::Cancelled, ErrorClass::DeadlineExceeded] {
            let result = client
                .certificate_not_found(
                    &RequestContext::new().0,
                    "cert-1",
                    Error::new(class),
                    WriteDispatch::NotSent,
                    (&target(&client), &SourceSet::default()),
                    &mut Evidence::for_write(),
                )
                .await;
            assert_eq!(result.class(), class);
            assert!(result.api_error().is_none());
            assert_eq!(server.requests(), 0);
        }
    }

    fn inventory_client() -> (Server, Client) {
        let body = br#"{"listData":[],"page":1,"pageSize":10000,"totalPage":0,"totalItem":0}"#;
        let server = Server::start(vec![Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }]);
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_project_id("proj-1".into())
                .with_static_token(Secret::new("toy-token"))
                .with_endpoint_overrides(EndpointOverrides {
                    vlb: Some(format!("{}/regional/", server.origin)),
                    ..EndpointOverrides::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let client = Client::new(&config);
        (server, client)
    }

    #[tokio::test]
    async fn terminal_404_refusal_never_starts_certificate_inventory() {
        let (server, client) = inventory_client();
        let error = crate::wire::product::operation::unsafe_guard_response(GET_CERT)
            .with_observed_http_status(StatusCode::NOT_FOUND);
        let result = client
            .certificate_not_found(
                &RequestContext::new().0,
                "cert-1",
                error,
                WriteDispatch::NotSent,
                (&target(&client), &SourceSet::default()),
                &mut Evidence::for_write(),
            )
            .await;
        assert!(result.receipt_refused());
        assert_eq!(server.requests(), 0);
    }

    #[tokio::test]
    async fn provider_invalid_response_without_its_proof_never_starts_certificate_inventory() {
        let (server, client) = inventory_client();
        let api = crate::ApiError::without_fallback(
            GET_CERT,
            Some(404),
            crate::error::SafeText::new("InvalidResponse", &[]),
            crate::error::SafeText::new("", &[]),
            false,
        )
        .with_provider_code();
        let error = Error::from_api(api);
        assert!(error.receipt_refused());
        let result = client
            .certificate_not_found(
                &RequestContext::new().0,
                "cert-1",
                error,
                WriteDispatch::NotSent,
                (&target(&client), &SourceSet::default()),
                &mut Evidence::for_write(),
            )
            .await;
        assert!(result.receipt_refused());
        assert!(!result.has_class(ErrorClass::NotFound));
        assert_eq!(server.requests(), 0);
    }
}
