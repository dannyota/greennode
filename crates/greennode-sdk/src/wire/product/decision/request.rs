use super::Pass;
use crate::{Error, wire::product::operation};
use http::Method;
use url::Url;

const CALLER: (&str, &str) = ("iam.GetCallerIdentity", "accounts-api/v1/auth/userinfo");
const PROJECTS: (&str, &str) = ("project.ListProjects", "v1/projects");

pub(in crate::wire::product) fn admit(
    pass: Option<&Pass>,
    descriptor: Option<(&'static str, &'static str)>,
    (method, url, recovery): (&Method, &Url, bool),
) -> Result<(), Box<Error>> {
    let operation = pass
        .map(|pass| pass.operation)
        .or(descriptor.map(|(id, _)| id))
        .unwrap_or("");
    let refusal = || Box::new(operation::unsafe_guard_response(operation));
    if super::revoked() {
        return Err(refusal());
    }
    let Some(pass) = pass else {
        return Ok(());
    };
    let state = pass.state.lock().map_err(|_| refusal())?;
    if state.restart_pending {
        return Err(refusal());
    }
    let descriptor = descriptor.ok_or_else(refusal)?;
    let mut bare = url.clone();
    if url.query().is_some() || url.fragment().is_some() {
        return Err(refusal());
    }
    bare.set_query(None);
    let route = &pass.route;
    let resource = descriptor == (route.operation, route.template)
        && *method == route.method
        && recovery == route.recovery
        && bare
            .as_str()
            .strip_prefix(pass.base.as_str())
            .and_then(|rest| placeholders(route.template.trim_matches('/'), rest))
            .is_some_and(|values| {
                !route.probe_project
                    || values.is_empty()
                    || state.project.as_deref() == values.first().copied()
            });
    let probe = *method == Method::GET
        && [(CALLER, &pass.probes.0), (PROJECTS, &pass.probes.1)]
            .iter()
            .any(|(expected, prefix)| {
                descriptor == *expected && bare.as_str() == format!("{prefix}{}", expected.1)
            });
    if resource || probe {
        Ok(())
    } else {
        Err(refusal())
    }
}

fn placeholders<'a>(template: &str, rest: &'a str) -> Option<Vec<&'a str>> {
    let mut parts = template.split("{}");
    let mut rest = rest.strip_prefix(parts.next()?)?;
    let parts: Vec<&str> = parts.collect();
    let mut values = Vec::with_capacity(parts.len());
    for (index, literal) in parts.iter().enumerate() {
        let end = if index + 1 == parts.len() {
            rest.strip_suffix(literal).map(str::len)?
        } else {
            rest.char_indices()
                .skip(1)
                .map(|(at, _)| at)
                .find(|at| rest[*at..].starts_with(literal))?
        };
        let value = &rest[..end];
        if value.is_empty() || value.contains('/') {
            return None;
        }
        values.push(value);
        rest = &rest[end + literal.len()..];
    }
    rest.is_empty().then_some(values)
}
