use super::*;

descriptor!(
    QUOTE_CREATE_VOLUME_INPUT,
    volume::CreateVolumeInput,
    check_input_source,
    [
        field!(
            "Name",
            flag("name", "string", false),
            as_str,
            String,
            name,
            Requirement::Optional
        ),
        field!(
            "ZoneID",
            flag("zone-id", "string", true),
            as_str,
            String,
            zone_id,
            Requirement::Nonzero(|input| !input.zone_id.is_empty())
        ),
        field!(
            "Size",
            flag("size", "int", true),
            as_i64,
            i64,
            size,
            Requirement::Nonzero(|input| input.size != 0)
        ),
        field!(
            "VolumeTypeID",
            flag("volume-type-id", "string", true),
            as_str,
            String,
            volume_type_id,
            Requirement::Nonzero(|input| !input.volume_type_id.is_empty())
        ),
        field!(
            "EncryptionTypeID",
            flag("encryption-type-id", "string", false),
            as_str,
            String,
            encryption_type_id,
            Requirement::Optional
        ),
        field!(
            "AutoRenew",
            flag("auto-renew", "bool", false),
            as_bool,
            bool,
            auto_renew,
            Requirement::Optional
        ),
        field!("MaxPrice", as_f64, max_price),
        field!("NoWait", as_bool, no_wait)
    ]
);

pub(super) const QUOTE_CREATE_VOLUME: Operation = read!(
    "quote-create-volume",
    "volume.QuoteCreateVolume",
    "Quote create volume",
    &[
        flag("name", "string", false),
        flag("zone-id", "string", true),
        flag("size", "int", true),
        flag("volume-type-id", "string", true),
        flag("encryption-type-id", "string", false),
        flag("auto-renew", "bool", false)
    ],
    &[
        flag("MaxPrice", "float64", false),
        flag("NoWait", "bool", false)
    ],
    &[],
    "greennode volume quote-create-volume --zone-id <zone-id> --size <size> --volume-type-id <volume-type-id>",
    &[
        "Never orders anything: prices the volume CreateVolumeInput describes without sending a create. OptimumPrice and every other price are VND a month, one prepaid period. Needs only --zone-id, --size, and --volume-type-id; --name is optional here and required by create-volume. The CLI does not send --name or any other unpriced field to the billing gateway. Ignores MaxPrice and NoWait even when an inline --cli-input-json value sets them: both govern only an actual create.",
        "--encryption-type-id creates an encrypted volume. The ID comes from volume list-encryption-types: aes-xts-plain64_128 or aes-xts-plain64_256. An unknown ID is refused by the server. An encrypted volume costs the same price as a plain one of the same size and type, live. Read the encryption type back with volume get-volume; get-underlying-volume does not carry it. Prices are VND totals that include VAT; the API gives no VAT breakdown.",
    ],
    QUOTE_CREATE_VOLUME_INPUT,
    quote_create_volume,
    DEFAULT_VIEW
);

handler!(
    quote_create_volume,
    volume::CreateVolumeInput,
    std::convert::identity
);

descriptor!(
    QUOTE_RESIZE_VOLUME_INPUT,
    volume::ResizeVolumeInput,
    check_input_source,
    [
        field!(
            "VolumeID",
            flag("volume-id", "string", true),
            as_str,
            String,
            volume_id,
            Requirement::Nonzero(|input| !input.volume_id.is_empty())
        ),
        field!(
            "Size",
            flag("size", "int", true),
            as_i64,
            i64,
            size,
            Requirement::Nonzero(|input| input.size != 0)
        ),
        field!("MaxPrice", as_f64, max_price),
        field!("NoWait", as_bool, no_wait)
    ]
);

pub(super) const QUOTE_RESIZE_VOLUME: Operation = read!(
    "quote-resize-volume",
    "volume.QuoteResizeVolume",
    "Quote resize volume",
    &[flag("volume-id", "string", true), flag("size", "int", true)],
    &[
        flag("MaxPrice", "float64", false),
        flag("NoWait", "bool", false)
    ],
    &[],
    "greennode volume quote-resize-volume --volume-id <volume-id> --size <size>",
    &[
        "Reads the volume first, on every call, for its current size and type, then prices the grow --size describes without sending it. OptimumPrice is the signed quoted adjustment in VND for the remaining period. A negative value is an expected credit, not a confirmed refund. JSON, table, and text retain the minus sign. This read accepts credits; resize-volume still refuses nonpositive quotes. Ignores MaxPrice and NoWait, which govern only an actual resize. Runs in read-only mode. Prices are VND totals that include VAT; the API gives no VAT breakdown."
    ],
    QUOTE_RESIZE_VOLUME_INPUT,
    quote_resize_volume,
    DEFAULT_VIEW
);

handler!(
    quote_resize_volume,
    volume::ResizeVolumeInput,
    std::convert::identity
);
