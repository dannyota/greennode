use super::Pass;
use crate::{Error, wire::product::operation};
use http::Method;
use url::Url;

const CALLER: (&str, &str) = ("iam.GetCallerIdentity", "accounts-api/v1/auth/userinfo");
const PROJECTS: (&str, &str) = ("project.ListProjects", "v1/projects");

pub(in crate::wire::product) fn admit(
    pass: Option<&Pass>,
    descriptor: Option<(&'static str, &'static str)>,
    (method, url, recovery): (&Method, Option<&Url>, bool),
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
    let (id, template) = descriptor.ok_or_else(refusal)?;
    if *method == Method::GET && ((id, template) == CALLER || (id, template) == PROJECTS) {
        return Ok(());
    }
    let route = &pass.route;
    if id != route.operation
        || template != route.template
        || *method != route.method
        || recovery != route.recovery
    {
        return Err(refusal());
    }
    let Some(url) = url else {
        return Ok(());
    };
    let mut bare = url.clone();
    bare.set_query(None);
    bare.set_fragment(None);
    let rest = bare
        .as_str()
        .strip_prefix(pass.base.as_str())
        .ok_or_else(refusal)?;
    let values = placeholders(route.template.trim_matches('/'), rest).ok_or_else(refusal)?;
    if route.probe_project {
        let project = state.project.as_deref().ok_or_else(refusal)?;
        if values.first() != Some(&project) {
            return Err(refusal());
        }
    }
    Ok(())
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
