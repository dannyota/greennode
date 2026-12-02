use super::Client;
use super::inventory::{PAGE, Page, get_input, id, list_input, output, page_values, plain};
use super::wire::{ReadGuards, failure, requires_failure};
use crate::model::wire::{Field, WireField, go_json, model};
use crate::wire::product::{evidence::Evidence, identifier};
use crate::wire::strict_json::{Shape, ShapeField, validate};
use crate::{Error, ErrorClass, Failure, List, PagedList, RequestContext};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

const LIST: super::wire::Read = plain(
    "monitor.ListChannels",
    "notification-gateway/api/v1/notification/list/typeSearch",
);
const TYPES: super::wire::Read = plain(
    "monitor.ListChannelTypes",
    "notification-gateway/api/v1/type/list",
);
const TYPE_LIST: Shape<'static> = Shape::Object(&[ShapeField {
    name: "lstData",
    shape: Shape::Array(&Shape::Any),
}]);
const NOTIFICATION_TYPE: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "id",
        shape: Shape::Any,
    },
    ShapeField {
        name: "name",
        shape: Shape::Any,
    },
    ShapeField {
        name: "description",
        shape: Shape::Any,
    },
]);
const GUARD_CHANNEL: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "id",
        shape: Shape::Any,
    },
    ShapeField {
        name: "name",
        shape: Shape::Any,
    },
    ShapeField {
        name: "address",
        shape: Shape::Any,
    },
    ShapeField {
        name: "header",
        shape: Shape::Any,
    },
    ShapeField {
        name: "typeNotification",
        shape: NOTIFICATION_TYPE,
    },
    ShapeField {
        name: "metricMappingId",
        shape: Shape::Any,
    },
    ShapeField {
        name: "createdDate",
        shape: Shape::Any,
    },
    ShapeField {
        name: "updatedDate",
        shape: Shape::Any,
    },
]);
const GUARD_PAGE: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "lstData",
        shape: Shape::Array(&GUARD_CHANNEL),
    },
    ShapeField {
        name: "page",
        shape: Shape::Any,
    },
    ShapeField {
        name: "pageSize",
        shape: Shape::Any,
    },
    ShapeField {
        name: "totalPage",
        shape: Shape::Any,
    },
    ShapeField {
        name: "totalItem",
        shape: Shape::Any,
    },
]);
const REDACTED: &str = "<redacted>";

get_input!(
    /// Selects the channel to locate across pages.
    GetChannelInput,
    /// Channel identifier.
    channel_id
);
list_input!(
    /// Selects the available channel types.
    ListChannelTypesInput
);

/// Filters and pagination for notification channels.
#[derive(Clone, Default)]
pub struct ListChannelsInput {
    /// Channel type filter. Empty selects every type.
    pub r#type: String,
    /// One-based page. Non-positive values select the first page.
    pub page: i64,
    /// Requested page size. A non-positive value selects 10000.
    pub size: i64,
}
crate::error::debug_record!(ListChannelsInput { r#type, page, size });

/// One page of notification channels.
pub type ListChannelsOutput = PagedList<Channel>;
/// Channel types available to the account.
pub type ListChannelTypesOutput = List<ChannelType>;

/// Selected notification channel.
#[derive(Clone, Serialize)]
pub struct GetChannelOutput {
    /// The matching channel.
    #[serde(rename = "Channel")]
    pub channel: Channel,
}

crate::wire::product::output::public_fields!(GetChannelOutput { channel });

model! { @ true;
    /// A notification delivery type.
    pub struct ChannelType {
        /// Type identifier.
        id: String => "id", "ID";
        /// Type name.
        name: String => "name", "Name";
        /// Type description.
        description: String => "description", "Description";
    }
}

/// Header attached to a webhook notification.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ChannelHeader {
    /// Header name.
    pub key: String,
    /// Header value. May contain channel credentials.
    #[serde(serialize_with = "serialize_masked_header")]
    pub value: String,
}

fn serialize_masked_header<S: Serializer>(_: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(REDACTED)
}

/// Account notification channel.
#[derive(Clone, Default)]
pub struct Channel {
    /// Channel identifier.
    pub id: String,
    /// Channel name.
    pub name: String,
    /// Delivery address. May contain channel credentials.
    pub address: String,
    /// Provider delivery type.
    pub r#type: String,
    /// Configured headers. Values may contain channel credentials.
    pub headers: Vec<ChannelHeader>,
    /// Identifier used by metric alarms.
    pub metric_mapping_id: String,
    /// Provider creation timestamp text.
    pub created_date: String,
    /// Provider update timestamp text.
    pub updated_date: String,
    pub(super) masked_address: String,
    pub(super) raw_header: String,
}

impl Serialize for Channel {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut channel = serializer.serialize_struct("Channel", 8)?;
        channel.serialize_field("ID", &identifier::checked(&self.id))?;
        channel.serialize_field("Name", &self.name)?;
        channel.serialize_field("Address", self.display_address())?;
        channel.serialize_field("Type", &self.r#type)?;
        channel.serialize_field("Headers", &self.headers)?;
        channel.serialize_field(
            "MetricMappingID",
            &identifier::checked(&self.metric_mapping_id),
        )?;
        channel.serialize_field("CreatedDate", &self.created_date)?;
        channel.serialize_field("UpdatedDate", &self.updated_date)?;
        channel.end()
    }
}

impl fmt::Debug for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Channel")
            .field("id", &self.id)
            .field("type", &self.r#type)
            .finish_non_exhaustive()
    }
}
impl fmt::Debug for ChannelHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelHeader")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

crate::wire::product::output::public_fields!(custom_debug ChannelHeader { key, value });
crate::wire::product::output::public_fields!(custom_debug Channel { id, name, address, r#type, headers, metric_mapping_id, created_date, updated_date; masked_address, raw_header });

model! { @ true; struct ChannelWire {
    id: String => "id", "ID";
    name: String => "name", "Name";
    address: String => "address", "Address";
    notification: ChannelType => "typeNotification", "Type";
    header: String => "header", "Header";
    mapping: String => "metricMappingId", "MetricMappingID";
    created: String => "createdDate", "CreatedDate";
    updated: String => "updatedDate", "UpdatedDate";
}}
model! { @ true; struct HeaderWire {key:String=>"key","Key"; value:String=>"value","Value";} }
model! { @ true; struct TypesWire {items:Vec<ChannelType> =>"lstData","Items";} }

impl<'de> Deserialize<'de> for Channel {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let wire = ChannelWire::deserialize(d)?;
        let header = go_json(wire.header.as_bytes());
        let headers = if serde_json::from_str::<&serde_json::value::RawValue>(&header).is_ok() {
            validate(header.as_bytes(), &[], header.len())
                .map_err(|_| serde::de::Error::custom("duplicate response field"))?;
            let decoded = match serde_json::from_str::<Option<Vec<Field<HeaderWire>>>>(&header) {
                Ok(value) => value.unwrap_or_default(),
                Err(error) if error.to_string().starts_with("duplicate response field") => {
                    return Err(serde::de::Error::custom("duplicate response field"));
                }
                Err(_) => Vec::new(),
            };
            decoded
                .into_iter()
                .map(|Field(header)| ChannelHeader {
                    key: header.key,
                    value: header.value,
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok(Self {
            id: wire.id,
            name: wire.name,
            address: wire.address,
            r#type: wire.notification.name,
            headers,
            metric_mapping_id: wire.mapping,
            created_date: wire.created,
            updated_date: wire.updated,
            masked_address: String::new(),
            raw_header: wire.header,
        })
    }
}

pub(super) fn decoded_headers(raw: &str) -> Vec<ChannelHeader> {
    let header = go_json(raw.as_bytes());
    if validate(header.as_bytes(), &[], header.len()).is_ok() {
        serde_json::from_str::<Option<Vec<HeaderWire>>>(&header)
            .ok()
            .flatten()
            .unwrap_or_default()
            .into_iter()
            .map(|header| ChannelHeader {
                key: header.key,
                value: header.value,
            })
            .collect()
    } else {
        Vec::new()
    }
}

impl Channel {
    /// Returns this channel with addresses and headers masked for presentation.
    pub fn for_display(mut self) -> Self {
        self.address = self.display_address().to_owned();
        self.raw_header.clear();
        for header in &mut self.headers {
            header.value = REDACTED.into();
        }
        self
    }

    fn display_address(&self) -> &str {
        if matches!(self.r#type.as_str(), "Email" | "SMS" | "Telegram") {
            &self.address
        } else if self.masked_address.is_empty() {
            REDACTED
        } else {
            &self.masked_address
        }
    }
}

impl WireField for Channel {
    fn redact(&mut self, evidence: &Evidence) -> bool {
        let safe = id(&mut self.id, evidence)
            && id(&mut self.metric_mapping_id, evidence)
            && [
                &mut self.name,
                &mut self.address,
                &mut self.r#type,
                &mut self.created_date,
                &mut self.updated_date,
            ]
            .into_iter()
            .all(|value| value.redact(evidence))
            && self
                .headers
                .iter_mut()
                .all(|header| header.key.redact(evidence) && header.value.redact(evidence));
        self.masked_address = mask_address(&self.address).unwrap_or_else(|| REDACTED.into());
        safe && !evidence.text_reflects(REDACTED) && self.masked_address.redact(evidence)
    }
}
fn mask_address(address: &str) -> Option<String> {
    if address.contains('\\') {
        return None;
    }
    let (_, rest) = address.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    if authority.is_empty()
        || authority.contains('%')
        || authority
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    let (before_fragment, fragment) = address.split_once('#').unwrap_or((address, ""));
    if before_fragment.bytes().any(|byte| byte.is_ascii_control()) {
        return None;
    }
    let (hierarchy, _) = before_fragment
        .split_once('?')
        .unwrap_or((before_fragment, ""));
    if [hierarchy, fragment].iter().any(|part| {
        let bytes = part.as_bytes();
        bytes.iter().enumerate().any(|(at, byte)| {
            *byte == b'%'
                && !bytes
                    .get(at + 1..at + 3)
                    .is_some_and(|escape| escape.iter().all(u8::is_ascii_hexdigit))
        })
    }) {
        return None;
    }
    let parsed = url::Url::parse(address).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let validated = url::Url::parse(&format!("{}://{authority}/", parsed.scheme())).ok()?;
    if validated.host()? != parsed.host()?
        || validated.port() != parsed.port()
        || !validated.username().is_empty()
        || validated.password().is_some()
    {
        return None;
    }
    Some(format!("{}://{authority}/{REDACTED}", parsed.scheme()))
}

impl Client {
    /// Lists provider-supported delivery types.
    pub async fn list_channel_types(
        &self,
        ctx: &RequestContext,
        _: ListChannelTypesInput,
    ) -> Result<ListChannelTypesOutput, Failure<ListChannelTypesOutput>> {
        crate::wire::product::exit::finish!("monitor.ListChannelTypes", async {
            let mut evidence = Evidence::new();
            let raw = self
                .read(ctx, &TYPES, &[], &[], &mut evidence)
                .await
                .map_err(failure)?;
            let Field(mut wire): Field<TypesWire> =
                output(&raw, &TYPE_LIST, &TYPES, &evidence).map_err(failure)?;
            if !wire
                .items
                .iter_mut()
                .all(|item| id(&mut item.id, &evidence) && item.redact(&evidence))
            {
                return Err(failure(TYPES.invalid(&evidence)));
            }
            Ok(List { items: wire.items })
        }; monitor)
    }
    /// Lists one page of notification channels.
    pub async fn list_channels(
        &self,
        ctx: &RequestContext,
        input: ListChannelsInput,
    ) -> Result<ListChannelsOutput, Failure<ListChannelsOutput>> {
        crate::wire::product::exit::finish!("monitor.ListChannels", async {
            super::credit_inputs(&[&input.r#type]);
            let mut evidence = Evidence::new();
            let mut page = self
                .channel_page(ctx, &input, &mut evidence)
                .await
                .map_err(failure)?;
            if !page.items.redact(&evidence) {
                return Err(failure(LIST.invalid(&evidence)));
            }
            Ok(page)
        }; monitor)
    }
    /// Finds a channel by identifier across the account's channel pages.
    pub async fn get_channel(
        &self,
        ctx: &RequestContext,
        input: GetChannelInput,
    ) -> Result<GetChannelOutput, Failure<GetChannelOutput>> {
        crate::wire::product::exit::finish!("monitor.GetChannel", async {
            super::credit_inputs(&[&input.channel_id]);
            const OP: &str = "monitor.GetChannel";
            if input.channel_id.is_empty() {
                return Err(requires_failure(OP, "ChannelID"));
            }
            let mut evidence = Evidence::new();
            let mut jitter = || self.session.retry_jitter();
            let runtime = self
                .session
                .runtime(ctx, &mut jitter)
                .map_err(|error| failure(*error))?;
            if let Some(credentials) = runtime.configured_credentials {
                evidence.absorb(credentials);
            }
            if evidence.id_reflects(&input.channel_id) {
                return Err(requires_failure(OP, "ChannelID"));
            }
            let mut seen = 0_i64;
            for page in 1..=1000 {
                let list = self
                    .channel_page(
                        ctx,
                        &ListChannelsInput {
                            page,
                            ..Default::default()
                        },
                        &mut evidence,
                    )
                    .await
                    .map_err(failure)?;
                if evidence.id_reflects(&input.channel_id) {
                    return Err(failure(LIST.invalid(&evidence)));
                }
                let count = i64::try_from(list.items.len()).unwrap_or(i64::MAX);
                for mut channel in list.items {
                    if channel.id == input.channel_id {
                        if !channel.redact(&evidence) {
                            return Err(failure(LIST.invalid(&evidence)));
                        }
                        return Ok(GetChannelOutput { channel });
                    }
                }
                seen = seen.saturating_add(count);
                if count == 0 || seen >= list.total_item {
                    break;
                }
            }
            let message = format!("vngcloud: resource not found: channel {}", input.channel_id);
            let message = crate::wire::product::response::sanitize_error_text(
                &message,
                evidence.credentials(),
            );
            Err(failure(
                Error::new(ErrorClass::NotFound).with_outer_detail(message.as_str().to_owned()),
            ))
        }; monitor)
    }
    pub(super) async fn find_channel(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        (operation, privacy): (&'static str, &mut Evidence),
    ) -> Result<Channel, Error> {
        let mut seen = 0_i64;
        for page in 1..=1000 {
            let list = self
                .channel_page_guard(
                    ctx,
                    &ListChannelsInput {
                        page,
                        ..Default::default()
                    },
                    evidence,
                    (operation, privacy),
                )
                .await?;
            if evidence.id_reflects(id) {
                return Err(LIST.invalid(evidence));
            }
            let count = i64::try_from(list.items.len()).unwrap_or(i64::MAX);
            if let Some(channel) = list.items.into_iter().find(|channel| channel.id == id) {
                return Ok(channel);
            }
            seen = seen.saturating_add(count);
            if count == 0 || seen >= list.total_item {
                break;
            }
        }
        let message = format!("vngcloud: not found: channel {id}");
        let message =
            crate::wire::product::response::sanitize_error_text(&message, evidence.credentials());
        Err(Error::new(ErrorClass::NotFound).with_outer_detail(message.as_str().to_owned()))
    }

    async fn channel_page_guard(
        &self,
        ctx: &RequestContext,
        input: &ListChannelsInput,
        evidence: &mut Evidence,
        (operation, privacy): (&'static str, &mut Evidence),
    ) -> Result<ListChannelsOutput, Error> {
        let (page, size) = page_values(input.page, input.size, 1, 10000);
        let query = [
            ("type", input.r#type.as_str()),
            ("field", ""),
            ("searchtext", ""),
            ("page", page.as_str()),
            ("size", size.as_str()),
        ];
        let result = crate::wire::product::guard::Guarded::read_preflight(
            evidence,
            async |evidence| {
                self.read_status_projected(
                    ctx,
                    &LIST,
                    (&[], &query),
                    evidence,
                    ReadGuards::page(),
                    |raw, evidence| {
                        let wire: Option<Page<Channel>> =
                            super::wire::decode_typed(&raw, &GUARD_PAGE, &LIST, evidence)?;
                        let wire = wire.unwrap_or_default();
                        for Field(channel) in wire.items.iter().flatten() {
                            super::channel_writes::admit_channel_response(
                                channel, operation, evidence, privacy,
                            )?;
                        }
                        wire.into_page(false, &LIST, evidence)
                    },
                )
                .await
                .map(|(_, page, _, _)| page)
            },
            |error| *error,
        )
        .await?;
        let page = result.into_checked(evidence).map_err(|error| *error)?;
        evidence
            .keep_decoded_operands(LIST.id, &page)
            .map_err(|error| *error)?;
        Ok(page)
    }

    async fn channel_page(
        &self,
        ctx: &RequestContext,
        input: &ListChannelsInput,
        evidence: &mut Evidence,
    ) -> Result<ListChannelsOutput, Error> {
        let (page, size) = page_values(input.page, input.size, 1, 10000);
        let query = [
            ("type", input.r#type.as_str()),
            ("field", ""),
            ("searchtext", ""),
            ("page", page.as_str()),
            ("size", size.as_str()),
        ];
        let raw = self.read(ctx, &LIST, &[], &query, evidence).await?;
        let wire: Option<Page<Channel>> = output(&raw, &PAGE, &LIST, evidence)?;
        wire.unwrap_or_default().into_page(false, &LIST, evidence)
    }
}

#[cfg(test)]
mod tests {
    use super::{Channel, mask_address};

    #[test]
    fn masks_whole_webhook_with_ascii_controls_before_fragment() {
        for control in ['\t', '\n', '\u{7f}'] {
            for template in [
                "htt{}ps://example.test/path",
                "https://user{}@example.test/path",
                "https://exam{}ple.test/path",
                "https://example.test/control{}/path",
                "https://example.test/path?q={}value",
            ] {
                let address = template.replace("{}", &control.to_string());
                assert!(
                    mask_address(&address).is_none(),
                    "ASCII control U+{:04x}",
                    control as u32
                );
            }
        }
    }

    #[test]
    fn masks_whole_webhook_with_invalid_percent_escape_in_path() {
        assert!(super::mask_address("https://example.test/resource%2z").is_none());
    }

    #[test]
    fn webhook_retains_explicit_host_and_default_port() {
        assert_eq!(
            mask_address("https://Example.test:443/private").as_deref(),
            Some("https://Example.test:443/<redacted>")
        );
    }

    #[test]
    fn webhook_requires_explicit_authority() {
        assert_eq!(mask_address("https:example.test/private"), None);
        assert_eq!(
            mask_address("https://example.test:8443/private").as_deref(),
            Some("https://example.test:8443/<redacted>")
        );
    }

    #[test]
    fn null_header_preserves_other_entries() {
        let raw = r#"{"header":"[{\"key\":\"a\",\"value\":\"x\"},null,{\"key\":\"b\",\"value\":\"y\"}]"}"#;
        let channel: Channel = serde_json::from_str(raw).unwrap();
        assert_eq!(channel.headers.len(), 3);
        assert_eq!(channel.headers[0].key, "a");
        assert_eq!(channel.headers[1].key, "");
        assert_eq!(channel.headers[2].key, "b");
    }

    #[test]
    fn channel_header_alias_collision_is_rejected() {
        let duplicate = r#"{"header":"[{\"key\":\"a\",\"Key\":\"b\"}]"}"#;
        let valid = r#"{"header":"[{\"key\":\"a\",\"value\":\"b\"}]"}"#;
        assert!(serde_json::from_str::<Channel>(duplicate).is_err());
        assert!(serde_json::from_str::<Channel>(valid).is_ok());
    }

    #[test]
    fn webhook_mask_rejects_ambiguous_authority() {
        assert_eq!(mask_address(r"https://example.test\secret/path"), None);
        assert_eq!(
            mask_address("https://example.test:8443/path"),
            Some("https://example.test:8443/<redacted>".to_owned())
        );
    }
}
