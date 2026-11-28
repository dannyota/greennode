use super::SentCredentials;
use crate::wire::product::response::BodyMatcher;
use url::Url;

pub(super) fn uri_contains_with_matcher(url: &Url, matcher: &BodyMatcher<'_>) -> bool {
    matcher.raw_or_percent_decoded(url.path().as_bytes())
        || url
            .query()
            .is_some_and(|part| matcher.raw_or_percent_decoded(part.as_bytes()))
}
pub(in crate::wire::product) fn uri_reflects_credential_forms(
    url: &Url,
    credentials: &SentCredentials,
) -> bool {
    let matcher = BodyMatcher::new(credentials, url.as_str().len());
    !matcher.budget().charge(0)
        || !credentials.values().is_empty()
            && (matcher.error_text_reflects(url.path())
                || url
                    .query()
                    .is_some_and(|part| matcher.error_text_reflects(part)))
}

pub(super) fn redirect_target(
    current: &Url,
    op: &super::Operation<'_>,
    hops: usize,
    visited: &std::collections::HashSet<Url>,
    location: &http::HeaderValue,
    auth: super::Auth<'_>,
    credentials: &SentCredentials,
) -> Result<Url, super::redirect::Refusal> {
    use super::redirect::{self, Refusal};
    let location = location.to_str().map_err(|_| Refusal::Invalid)?;
    let next = redirect::decide(
        current,
        redirect::Operation {
            class: op.class,
            method: &op.method,
            retry: op.retry,
            no_redirect: op.no_redirect,
        },
        hops,
        visited,
        location,
    )
    .map_err(|refusal| {
        if refusal == Refusal::Origin {
            redirect::describe_origin(current, location, credentials)
        } else {
            refusal
        }
    })?;
    let matcher = BodyMatcher::new(credentials, location.len() + next.as_str().len());
    let reflected = match auth {
        super::Auth::Bearer(_) => matcher.reflects(location.as_bytes(), false),
        _ => {
            !credentials.values().is_empty()
                && (matcher.error_text_reflects(next.path())
                    || next
                        .query()
                        .is_some_and(|part| matcher.error_text_reflects(part)))
        }
    };
    let reflected_path = next
        .path_segments()
        .into_iter()
        .flatten()
        .any(|segment| matcher.reflects(segment.as_bytes(), true));
    let reflected_query = next.query().is_some_and(|query| {
        query.split('&').any(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            [key, value]
                .into_iter()
                .any(|part| matcher.reflects(part.as_bytes(), true))
        })
    });
    if reflected || reflected_path || reflected_query || uri_contains_with_matcher(&next, &matcher)
    {
        return Err(Refusal::Invalid);
    }
    Ok(next)
}
