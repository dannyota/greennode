use std::collections::BTreeMap;

use crate::wire::s3::Reply;

use super::ObjectClient;

const USER_PREFIX: &str = "x-amz-meta-";
const USER_FIELDS: usize = 64;
const USER_BYTES: usize = 8192;

#[allow(
    dead_code,
    reason = "Native object operations will project screened response metadata"
)]
impl ObjectClient {
    pub(super) fn metadata_value(&self, reply: &Reply, value: &str, bound: usize) -> bool {
        value.len() <= bound
            && !value.bytes().any(|byte| byte.is_ascii_control())
            && !credential_marker(value)
            && !self.sender.reflects(value, Some(&reply.signature))
    }

    pub(super) fn scalar_header<'a>(
        &self,
        reply: &'a Reply,
        name: &str,
        bound: usize,
    ) -> Option<&'a str> {
        let headers = reply.headers().get_all(name);
        let mut values = headers.iter();
        let value = std::str::from_utf8(values.next()?.as_bytes()).ok()?;
        (values.next().is_none() && self.metadata_value(reply, value, bound)).then_some(value)
    }

    pub(super) fn user_metadata(&self, reply: &Reply) -> BTreeMap<String, String> {
        let mut metadata = BTreeMap::new();
        let mut total = 0;
        let mut names: Vec<_> = reply
            .headers()
            .keys()
            .map(http::HeaderName::as_str)
            .filter_map(|name| name.strip_prefix(USER_PREFIX).map(|suffix| (suffix, name)))
            .collect();
        names.sort_unstable();
        for (suffix, name) in names {
            if metadata.len() == USER_FIELDS {
                break;
            }
            if suffix.is_empty()
                || !suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
                || !self.metadata_value(reply, suffix, 128)
            {
                continue;
            }
            if let Some(value) = self.scalar_header(reply, name, 2048) {
                let bytes = suffix.len() + value.len();
                if bytes <= USER_BYTES - total {
                    metadata.insert(suffix.to_owned(), value.to_owned());
                    total += bytes;
                }
            }
        }
        metadata
    }
}

fn credential_marker(value: &str) -> bool {
    let (_, folded) = crate::go_text::credential_key_forms(value.as_bytes());
    folded.contains("clientsecret")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        RequestContext, Secret, TestClock,
        wire::{
            s3::Request,
            test_server::{Response, Server},
        },
    };
    use std::time::Duration;

    #[tokio::test]
    async fn optional_metadata_only_keeps_unambiguous_noncredential_fields() {
        let canary = "toy-metadata-secret";
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nETag: first\r\netag: second\r\nX-Amz-Meta-C: retained\r\nX-Amz-Meta-a: {canary}\r\nX-Amz-Meta-B: client_secret=unused\r\nX-Amz-Meta-invalid.suffix: omitted\r\n\r\n"
        );
        let server = Server::start(vec![Response::Raw(raw.into_bytes())]);
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        let client = ObjectClient {
            sender: crate::wire::s3::Sender::loopback(
                &server,
                Secret::new("toy-access-id"),
                Secret::new(canary),
                Duration::from_secs(300),
                std::sync::Arc::new(clock),
            )
            .unwrap(),
        };
        let (ctx, _) = RequestContext::new();
        let reply = client
            .sender
            .send(
                &ctx,
                Request {
                    method: http::Method::HEAD,
                    path: "/bucket/key",
                    query: &[],
                    headers: http::HeaderMap::new(),
                    payload: crate::wire::s3::Payload::Empty,
                },
            )
            .await
            .unwrap();
        assert!(client.scalar_header(&reply, "etag", 1024).is_none());
        let metadata = client.user_metadata(&reply);
        assert!(metadata.len() == 1 && metadata.get("c").is_some_and(|value| value == "retained"));
        assert!(!client.metadata_value(&reply, reply.signature.expose_secret(), 64));
    }
}
