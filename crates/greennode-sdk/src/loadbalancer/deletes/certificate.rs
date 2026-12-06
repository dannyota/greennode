use super::*;

struct CertificateReconciliation(SourceSet);

impl crate::error::ReceiptDetail for CertificateReconciliation {}

pub(in crate::loadbalancer) fn with_certificate_reconciliation(
    reply: &crate::wire::product::sender::Response,
    error: Error,
    evidence: &Evidence,
) -> Error {
    if matches!(reply.status.as_u16(), 400 | 500..=599)
        && let Some(receipt) = reply.clean_receipt()
        && let Ok(proof) = receipt.guard_source((), ReceiptClass::Ordinary, evidence)
        && let Ok(sources) = proof.sources()
    {
        error.with_receipt_detail(CertificateReconciliation(sources.clone()))
    } else {
        error
    }
}

impl Client {
    pub(super) async fn check_certificate(
        &self,
        ctx: &RequestContext,
        id: &str,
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
                &SourceSet::default(),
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
        let sources = guarded.sources()?.clone();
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
        evidence: &mut Evidence,
    ) -> Error {
        use crate::wire::product::operation::{RefusedGuard, TerminalGuardRedirect};
        let mut error = error;
        let unresolved_404 = crate::wire::product::absence::is_not_found_diagnostic(&error);
        let reconciliation = match error.receipt_detail::<CertificateReconciliation>() {
            Ok(proof) => proof.map(|proof| proof.0.clone()),
            Err(crate::error::terminal::Refused)
                if !unresolved_404
                    || TerminalGuardRedirect::is_in(&error)
                    || error.has_class(ErrorClass::InvalidInput)
                    || error.has_identity(ErrorClass::Cancelled)
                    || error.has_identity(ErrorClass::DeadlineExceeded) =>
            {
                return evidence.screen_error(error.into_terminal());
            }
            Err(crate::error::terminal::Refused) if dispatch == WriteDispatch::MayHaveBeenSent => {
                error = error.into_terminal();
                None
            }
            Err(crate::error::terminal::Refused) => {
                return evidence.screen_error(
                    crate::wire::product::operation::unsafe_guard_response(GET_CERT)
                        .with_cause(error.into_terminal()),
                );
            }
        };
        if crate::confirms_absence(&error, DELETE_CERT, "DELETE", CERT_ROUTE)
            || crate::confirms_absence(&error, GET_CERT, "GET", CERT_ROUTE)
            || TerminalGuardRedirect::is_in(&error)
            || error.has_class(ErrorClass::InvalidInput)
            || !(unresolved_404 || reconciliation.is_some())
        {
            return evidence.screen_error(error);
        }
        let trigger = reconciliation.unwrap_or_default();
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
                    &mut Evidence::for_write(),
                )
                .await;
            assert_eq!(result.class(), class);
            assert!(result.api_error().is_none());
            assert_eq!(server.requests(), 0);
        }
    }

    #[tokio::test]
    async fn terminal_404_refusal_never_starts_certificate_inventory() {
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
        let error = crate::wire::product::operation::unsafe_guard_response(GET_CERT)
            .with_observed_http_status(StatusCode::NOT_FOUND);
        let result = client
            .certificate_not_found(
                &RequestContext::new().0,
                "cert-1",
                error,
                WriteDispatch::NotSent,
                &mut Evidence::for_write(),
            )
            .await;
        assert!(result.receipt_refused());
        assert_eq!(server.requests(), 0);
    }
}
