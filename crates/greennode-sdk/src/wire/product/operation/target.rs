use crate::endpoint::Base;
use crate::{Error, ErrorClass};
use http::Method;
use url::Url;

pub(crate) struct RequestTarget {
    pub(in crate::wire::product) operation: &'static str,
    pub(in crate::wire::product) method: Method,
    pub(in crate::wire::product) route: &'static str,
    pub(in crate::wire::product) url: Url,
}

impl RequestTarget {
    pub(crate) fn new(
        base: &Base,
        operation: &'static str,
        method: Method,
        route: &'static str,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Self, Box<Error>> {
        let invalid = || Box::new(Error::new(ErrorClass::InvalidInput));
        let mut parts = route.split("{}");
        let mut rendered = parts.next().ok_or_else(invalid)?.to_owned();
        for id in path {
            let suffix = parts.next().ok_or_else(invalid)?;
            rendered.push_str(id);
            rendered.push_str(suffix);
        }
        if parts.next().is_some() {
            return Err(invalid());
        }
        let rendered = if rendered.is_empty() {
            base.to_string()
        } else {
            base.route(&rendered, &[]).map_err(|_| invalid())?
        };
        let mut url = Url::parse(&rendered).map_err(|_| invalid())?;
        let mut pairs = query.to_vec();
        pairs.sort_by(|left, right| left.0.cmp(right.0));
        if !pairs.is_empty() {
            let mut encoded = String::new();
            for (name, value) in pairs {
                if !encoded.is_empty() {
                    encoded.push('&');
                }
                crate::wire::product::request_roles::encode_query(name, &mut encoded);
                encoded.push('=');
                crate::wire::product::request_roles::encode_query(value, &mut encoded);
            }
            url.set_query(Some(&encoded));
        }
        Ok(Self {
            operation,
            method,
            route,
            url,
        })
    }
}
