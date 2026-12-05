use super::*;
use serde::Serialize;

macro_rules! write {
    ($name:literal, $sdk:literal, $help:literal, $kind:expr, $flags:expr, $example:literal, $notes:expr, $descriptor:ident, $execute:path) => {
        Operation {
            name: $name,
            sdk_operation: $sdk,
            short_help: $help,
            example: Some($example),
            presence_required_fields: &[],
            inherited_bindings: &[],
            kind: $kind,
            flags: $flags,
            json_fields: &[],
            extra_flags: &[],
            notes: $notes,
            handler: Some(Handler::new(
                &$descriptor,
                |selected, matches, invocation| {
                    Box::pin(dispatch::management(
                        invocation,
                        selected,
                        matches,
                        &$descriptor,
                        $execute,
                    ))
                },
            )),
        }
    };
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Attachment {
    volume: projection::VolumeView,
    changed: bool,
}
fn attachment(value: volume::AttachVolumeOutput) -> Attachment {
    Attachment {
        volume: projection::VolumeView(value.volume),
        changed: value.changed,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Creation {
    volume: projection::VolumeView,
    monthly_price: f64,
}
fn creation(value: volume::CreateVolumeOutput) -> Creation {
    Creation {
        volume: projection::VolumeView(value.volume),
        monthly_price: value.monthly_price,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Resize {
    volume: projection::VolumeView,
    quoted_adjustment: f64,
}
fn resize(value: volume::ResizeVolumeOutput) -> Resize {
    Resize {
        volume: projection::VolumeView(value.volume),
        quoted_adjustment: value.quoted_adjustment,
    }
}

descriptor!(
    ATTACH_VOLUME_INPUT,
    volume::AttachVolumeInput,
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
            "ServerID",
            flag("server-id", "string", true),
            as_str,
            String,
            server_id,
            Requirement::Nonzero(|input| !input.server_id.is_empty())
        ),
        field!(
            "NoWait",
            flag("no-wait", "bool", false),
            as_bool,
            bool,
            no_wait,
            Requirement::Optional
        )
    ]
);
handler!(attach_volume, volume::AttachVolumeInput, attachment);
pub(super) const ATTACH_VOLUME: Operation = write!(
    "attach-volume",
    "volume.AttachVolume",
    "Attach volume",
    Kind::Write,
    &[
        flag("volume-id", "string", true),
        flag("server-id", "string", true),
        flag("no-wait", "bool", false)
    ],
    "greennode volume attach-volume --volume-id <volume-id> --server-id <server-id>",
    &[
        "Already attached to --server-id: Changed is false and nothing is sent. Attached to a different server, the PUT reaches the server, which refuses it with its own error. Keeps the transport's normal PUT retries: a repeat is refused as already attached, never a second charge. Without --no-wait, waits up to 5 minutes for the volume to read IN-USE with --server-id among its attached servers; ERROR during that wait is WriteFailed, and the bound running out is NotSettled, a rerun is safe, since this command always reads first.",
        "An encrypted volume attached live to a server created with encrypted disks. Attaching one to any other server is untested, and the server may refuse it.",
        "If this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it.",
    ],
    ATTACH_VOLUME_INPUT,
    attach_volume
);

descriptor!(
    CREATE_VOLUME_INPUT,
    volume::CreateVolumeInput,
    check_input_source,
    [
        field!(
            "Name",
            flag("name", "string", true),
            as_str,
            String,
            name,
            Requirement::Nonzero(|input| !input.name.is_empty())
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
        field!(
            "MaxPrice",
            flag("max-price", "float64", false),
            as_f64,
            f64,
            max_price,
            Requirement::Optional
        ),
        field!(
            "NoWait",
            flag("no-wait", "bool", false),
            as_bool,
            bool,
            no_wait,
            Requirement::Optional
        )
    ]
);
handler!(create_volume, volume::CreateVolumeInput, creation);
pub(super) const CREATE_VOLUME: Operation = write!(
    "create-volume",
    "volume.CreateVolume",
    "Create volume",
    Kind::Write,
    &[
        flag("name", "string", true),
        flag("zone-id", "string", true),
        flag("size", "int", true),
        flag("volume-type-id", "string", true),
        flag("encryption-type-id", "string", false),
        flag("auto-renew", "bool", false),
        flag("max-price", "float64", false),
        flag("no-wait", "bool", false)
    ],
    "greennode volume create-volume --name <name> --zone-id <zone-id> --size <size> --volume-type-id <volume-type-id>",
    &[
        "Orders nothing above --max-price, default 0: a bare create-volume refuses with error code PriceAboveMax until --max-price is raised to at least the quoted price. A quote of 0 is refused as Unpriced whatever --max-price says. Lists volumes first. Refuses before the quote and order when a volume is already named --name exactly. The order itself is never retried after a failure that may have already reached the server; list volumes by name before ordering again rather than repeating this command. Without --no-wait, waits up to 5 minutes for the new volume to reach AVAILABLE, then prints it; a timeout, or ERROR during that wait, is NotSettled or WriteFailed, and this create must not be repeated. --no-wait returns at once with only the new volume's UUID and Name set.",
        "--encryption-type-id creates an encrypted volume. The ID comes from volume list-encryption-types: aes-xts-plain64_128 or aes-xts-plain64_256. An unknown ID is refused by the server. An encrypted volume costs the same price as a plain one of the same size and type, live. Read the encryption type back with volume get-volume; get-underlying-volume does not carry it.",
        "If this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it. Prices are VND totals that include VAT; the API gives no VAT breakdown.",
    ],
    CREATE_VOLUME_INPUT,
    create_volume
);

descriptor!(
    DELETE_VOLUME_INPUT,
    volume::DeleteVolumeInput,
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
            "NoWait",
            flag("no-wait", "bool", false),
            as_bool,
            bool,
            no_wait,
            Requirement::Optional
        )
    ]
);
handler!(
    delete_volume,
    volume::DeleteVolumeInput,
    std::convert::identity
);
pub(super) const DELETE_VOLUME: Operation = write!(
    "delete-volume",
    "volume.DeleteVolume",
    "Delete volume",
    Kind::DestructiveWrite,
    &[
        flag("volume-id", "string", true),
        flag("no-wait", "bool", false)
    ],
    "greennode volume delete-volume --volume-id <volume-id> --yes",
    &[
        "Destroys the volume's data; there is no undo. Refuses before deletion with error code VolumeInUse when a pre-delete read shows the volume attached to a server; detach it first. A verified missing volume in the guard returns NotFound (exit 4); an unverified guard 404 or DELETE 404 returns InvalidResponse (exit 1). Without --no-wait, waits up to 5 minutes for a verified 404 or DELETED; an unverified 404 or timeout returns NotSettled (exit 1), and ERROR returns WriteFailed. A vServer endpoint override is refused before any request.",
        "If this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it. The detail UUID must match --volume-id. Deletion requires AVAILABLE or ERROR, a null or empty serverId, a present empty serverIdList, and no listed serverNameList entries. A missing serverId, a missing or null serverIdList, conflicting, or unknown state sends no DELETE. Polling requests and sleeps use the earlier caller or five-minute deadline; late success cannot settle a write.",
    ],
    DELETE_VOLUME_INPUT,
    delete_volume
);

descriptor!(
    DETACH_VOLUME_INPUT,
    volume::DetachVolumeInput,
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
            "ServerID",
            flag("server-id", "string", true),
            as_str,
            String,
            server_id,
            Requirement::Nonzero(|input| !input.server_id.is_empty())
        ),
        field!(
            "AllowRunning",
            flag("allow-running", "bool", false),
            as_bool,
            bool,
            allow_running,
            Requirement::Optional
        ),
        field!(
            "NoWait",
            flag("no-wait", "bool", false),
            as_bool,
            bool,
            no_wait,
            Requirement::Optional
        )
    ]
);
handler!(detach_volume, volume::DetachVolumeInput, attachment);
pub(super) const DETACH_VOLUME: Operation = write!(
    "detach-volume",
    "volume.DetachVolume",
    "Detach volume",
    Kind::DestructiveWrite,
    &[
        flag("volume-id", "string", true),
        flag("server-id", "string", true),
        flag("allow-running", "bool", false),
        flag("no-wait", "bool", false)
    ],
    "greennode volume detach-volume --volume-id <volume-id> --server-id <server-id> --yes",
    &[
        "Needs --yes: detaching a volume can lose unwritten data if it is still mounted. Not attached to --server-id: Changed is false and nothing is sent. Otherwise always reads --server-id next, --allow-running included, since the boot-volume guard below needs that read regardless. Refuses before detaching with error code BootVolume when the volume is --server-id's own boot volume, or when that read cannot confirm --server-id's boot volume at all; a server cannot boot without one. Refuses before detaching with error code ServerRunning when --server-id is not STOPPED and --allow-running is not set, since the volume may be mounted there and detaching it under a mounted filesystem can lose unwritten data; stop the server first, or unmount it yourself and pass --allow-running to skip only this status check. Keeps the transport's normal PUT retries: a repeat is refused as already available, never a second charge. Without --no-wait, waits up to 5 minutes for the volume to read AVAILABLE; ERROR during that wait is WriteFailed, and the bound running out is NotSettled, a rerun is safe, since this command always reads first.",
        "If this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it.",
    ],
    DETACH_VOLUME_INPUT,
    detach_volume
);

descriptor!(
    RESIZE_VOLUME_INPUT,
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
        field!(
            "MaxPrice",
            flag("max-price", "float64", false),
            as_f64,
            f64,
            max_price,
            Requirement::Optional
        ),
        field!(
            "NoWait",
            flag("no-wait", "bool", false),
            as_bool,
            bool,
            no_wait,
            Requirement::Optional
        )
    ]
);
handler!(resize_volume, volume::ResizeVolumeInput, resize);
pub(super) const RESIZE_VOLUME: Operation = write!(
    "resize-volume",
    "volume.ResizeVolume",
    "Resize volume",
    Kind::DestructiveWrite,
    &[
        flag("volume-id", "string", true),
        flag("size", "int", true),
        flag("max-price", "float64", false),
        flag("no-wait", "bool", false)
    ],
    "greennode volume resize-volume --volume-id <volume-id> --size <size> --yes",
    &[
        "Needs --yes: a resize can charge more, and this design only grows a volume. Sends nothing above --max-price, default 0: a bare resize-volume refuses with error code PriceAboveMax until --max-price is raised to at least the quoted price. A quote at or below zero is refused as Unpriced, with the amount in the message. MaxPrice is VND for the quoted adjustment. Reads the volume and refuses before the quote and resize with error code InvalidUsage when --size is at or below the volume's current size, since shrinking would cut off the end of the data, and with error code UnexpectedStatus when the volume is neither AVAILABLE nor IN-USE. Resends the volume's own current volume type, so a type never changes by accident. The resize is sent at most once and never retried after a failure that may have already reached the server; check get-volume rather than repeating this command, since a repeat risks a second charge. Without --no-wait, waits up to 5 minutes for a read showing the new size with Status AVAILABLE or IN-USE; ERROR during that wait is WriteFailed, and the bound running out is NotSettled either way, check get-volume rather than repeating this command. The filesystem inside a server that has this volume attached must still be grown separately; this command only grows the block device.",
        "If this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it. Prices are VND totals that include VAT; the API gives no VAT breakdown.",
    ],
    RESIZE_VOLUME_INPUT,
    resize_volume
);
