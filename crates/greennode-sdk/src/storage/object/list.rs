use std::collections::HashMap;

use http::{HeaderMap, Method, StatusCode};
use zeroize::Zeroizing;

use crate::{
    Failure, RequestContext,
    wire::{
        product::options::allows_bucket,
        s3::{ReadFailure, Reply},
    },
};

use super::{
    ListObjectsInput, ListObjectsOutput, ObjectClient, ObjectSummary,
    error::{invalid, object_error},
    reads::{READ, read_send},
    xml::Fields,
};

const OP: &str = "storage.ListObjects";
const LIMIT: usize = 8 * 1024 * 1024;

#[expect(
    clippy::result_large_err,
    reason = "Matches the SDK Failure return contract"
)]
impl ObjectClient {
    /// Returns one complete ListObjectsV2 page without following its continuation token.
    pub async fn list_objects(
        &self,
        ctx: &RequestContext,
        input: ListObjectsInput,
    ) -> Result<ListObjectsOutput, Failure<ListObjectsOutput>> {
        crate::wire::s3::finish("storage.ListObjects", &self.sender, READ, async {
            if !(0..=1000).contains(&input.max_keys)
                || input.prefix.len() > 1024
                || !matches!(input.delimiter.as_str(), "" | "/")
                || !valid_token(&input.continuation_token)
            {
                return Err(invalid(
                    "valid list input and bounded filters are required",
                    READ,
                ));
            }
            if !allows_bucket(&input.bucket) {
                return Err(invalid("valid bucket is required", READ));
            }
            let max_keys = if input.max_keys == 0 {
                1000
            } else {
                input.max_keys
            };
            let max_keys_text = max_keys.to_string();
            let mut query = vec![
                ("list-type", "2"),
                ("encoding-type", "url"),
                ("max-keys", &max_keys_text),
            ];
            for (name, value) in [
                ("prefix", &input.prefix),
                ("delimiter", &input.delimiter),
                ("continuation-token", &input.continuation_token),
            ] {
                if !value.is_empty() {
                    query.push((name, value));
                }
            }
            let path = format!("/{}", input.bucket);
            let mut reply = self
                .send_empty(ctx, OP, Method::GET, &path, &query, HeaderMap::new())
                .await
                .map_err(read_send)?;
            if reply.observed_status() != StatusCode::OK {
                return Err(Failure::new(
                    self.response_error_with_condition(OP, &mut reply, false)
                        .await,
                    None,
                    READ,
                ));
            }
            let raw = reply.read(LIMIT).await.map(Zeroizing::new);
            let fail =
                |code, end| Failure::new(object_error(OP, Some(&reply), code, end), None, READ);
            let output = match raw {
                Ok(raw) => self.list_page(&reply, &raw, &input, max_keys),
                Err(ReadFailure::TooLarge) => Err(()),
                Err(ReadFailure::Context(end)) => return Err(fail("RequestFailed", Some(end))),
                Err(_) => return Err(fail("RequestFailed", None)),
            };
            if let Some(end) = reply.check() {
                return Err(fail("RequestFailed", Some(end)));
            }
            output.map_err(|()| fail("InvalidResponse", None))
        })
        .await
    }

    fn list_page(
        &self,
        reply: &Reply,
        raw: &[u8],
        input: &ListObjectsInput,
        max_keys: i32,
    ) -> Result<ListObjectsOutput, ()> {
        let (mut parser, _) = Fields::open(raw, LIMIT, &["ListBucketResult"])?;
        let mut items = Vec::new();
        let mut common_prefixes = Vec::new();
        let mut echoes = HashMap::new();
        while let Some(element) = parser.next()? {
            if !element.same_namespace {
                parser.skip()?;
                continue;
            }
            match element.name.as_str() {
                name @ ("Contents" | "CommonPrefixes") => {
                    if items.len() + common_prefixes.len() == max_keys as usize {
                        return Err(());
                    }
                    let prefix = name == "CommonPrefixes";
                    let entry = entry_fields(&mut parser, prefix)?;
                    if prefix {
                        let value = identity(reply, field(&entry, "Prefix"))?;
                        if input.delimiter != "/"
                            || !value.starts_with(&input.prefix)
                            || !value.ends_with('/')
                        {
                            return Err(());
                        }
                        common_prefixes.push(value);
                    } else {
                        items.push(self.summary(reply, &entry, &input.prefix)?);
                    }
                }
                "IsTruncated" => store(&mut parser, &mut echoes, element.name, 5)?,
                "EncodingType" | "Delimiter" => store(&mut parser, &mut echoes, element.name, 3)?,
                "Name" => store(&mut parser, &mut echoes, element.name, 255)?,
                "Prefix" => store(&mut parser, &mut echoes, element.name, 3072)?,
                "ContinuationToken" | "NextContinuationToken" => {
                    store(&mut parser, &mut echoes, element.name, 8192)?
                }
                "MaxKeys" | "KeyCount" => store(&mut parser, &mut echoes, element.name, 20)?,
                _ => parser.skip()?,
            }
        }
        parser.finish()?;
        if field(&echoes, "EncodingType") != "url" {
            return Err(());
        }
        let is_truncated = match field(&echoes, "IsTruncated") {
            "true" => true,
            "false" => false,
            _ => return Err(()),
        };
        validate_echoes(reply, &echoes, input, i64::from(max_keys))?;
        let token = echoes.remove("NextContinuationToken").unwrap_or_default();
        if !valid_token(&token)
            || reply.metadata_reflects(&token)
            || (is_truncated && (token.is_empty() || token == input.continuation_token))
            || (!is_truncated && !token.is_empty())
        {
            return Err(());
        }
        Ok(ListObjectsOutput {
            items,
            common_prefixes,
            max_keys,
            is_truncated,
            next_continuation_token: token,
        })
    }

    fn summary(&self, reply: &Reply, fields: &Map, prefix: &str) -> Result<ObjectSummary, ()> {
        let key = identity(reply, field(fields, "Key"))?;
        if !key.starts_with(prefix) {
            return Err(());
        }
        let optional = |name, limit| {
            let value = field(fields, name);
            if self.metadata_value(reply, value, limit) {
                value.to_owned()
            } else {
                String::new()
            }
        };
        Ok(ObjectSummary {
            key,
            size: number(reply, field(fields, "Size"))?,
            etag: optional("ETag", 1024),
            last_modified: self.xml_time(reply, field(fields, "LastModified")),
            storage_class: optional("StorageClass", 128),
        })
    }
}

type Map = HashMap<String, String>;

fn field<'a>(fields: &'a Map, key: &str) -> &'a str {
    fields.get(key).map_or("", String::as_str)
}

fn store(parser: &mut Fields<'_>, fields: &mut Map, name: String, limit: usize) -> Result<(), ()> {
    if fields.contains_key(&name) {
        return Err(());
    }
    fields.insert(name, parser.scalar(limit)?);
    Ok(())
}

fn entry_fields(parser: &mut Fields<'_>, prefix: bool) -> Result<Map, ()> {
    let mut fields = Map::new();
    while let Some(element) = parser.next()? {
        match (element.same_namespace, prefix, element.name.as_str()) {
            (true, true, "Prefix") | (true, false, "Key") => {
                store(parser, &mut fields, element.name, 3072)?
            }
            (true, false, "Size") => store(parser, &mut fields, element.name, 20)?,
            (true, false, "ETag") => store(parser, &mut fields, element.name, 1024)?,
            (true, false, "LastModified" | "StorageClass") => {
                store(parser, &mut fields, element.name, 128)?
            }
            _ => parser.skip()?,
        }
    }
    Ok(fields)
}

fn valid_token(value: &str) -> bool {
    value.len() <= 8192 && !value.bytes().any(|byte| byte.is_ascii_control())
}

fn unescape(raw: &str) -> Result<String, ()> {
    let mut decoded = Vec::with_capacity(raw.len());
    let mut bytes = raw.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let digits = [bytes.next().ok_or(())?, bytes.next().ok_or(())?];
            if !digits.iter().all(u8::is_ascii_hexdigit) {
                return Err(());
            }
            let [high, low] = digits.map(|digit| char::from(digit).to_digit(16));
            decoded.push((high.ok_or(())? * 16 + low.ok_or(())?) as u8);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).map_err(|_| ())
}

fn identity(reply: &Reply, raw: &str) -> Result<String, ()> {
    let value = unescape(raw)?;
    if value.is_empty() || value.len() > 1024 || raw.len() > 3072 || reply.metadata_reflects(&value)
    {
        return Err(());
    }
    Ok(value)
}

fn number(reply: &Reply, raw: &str) -> Result<i64, ()> {
    if raw.len() > 20
        || !raw.bytes().all(|byte| byte.is_ascii_digit())
        || reply.metadata_reflects(raw)
    {
        return Err(());
    }
    let value: i64 = raw.parse().map_err(|_| ())?;
    if reply.metadata_reflects(&value.to_string()) {
        return Err(());
    }
    Ok(value)
}

fn validate_echoes(
    reply: &Reply,
    fields: &Map,
    input: &ListObjectsInput,
    max_keys: i64,
) -> Result<(), ()> {
    for (name, value) in fields {
        let valid = match name.as_str() {
            "Name" => value == &input.bucket && !reply.metadata_reflects(value),
            "Prefix" | "Delimiter" => {
                let decoded = unescape(value)?;
                let expected = if name == "Prefix" {
                    &input.prefix
                } else {
                    &input.delimiter
                };
                value.len() <= if name == "Prefix" { 3072 } else { 3 }
                    && decoded == *expected
                    && !reply.metadata_reflects(&decoded)
            }
            "ContinuationToken" => {
                value == &input.continuation_token
                    && valid_token(value)
                    && !reply.metadata_reflects(value)
            }
            "MaxKeys" => number(reply, value)? == max_keys,
            "KeyCount" => number(reply, value)? <= max_keys,
            _ => true,
        };
        if !valid {
            return Err(());
        }
    }
    Ok(())
}
