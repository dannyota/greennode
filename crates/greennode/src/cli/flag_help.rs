use super::op::Field;

pub(super) const REQUIRED: &str = "; required (may be supplied via --cli-input-json)";

pub(super) fn global(name: &str) -> &'static str {
    match name {
        "profile" => "profile to use",
        "region" => "region to use",
        "project-id" => "project id to use",
        "output" => "output format: json, table, or text (default from the profile, else json)",
        "query" => "JMESPath query to filter output",
        "yes" => "confirm a destructive or permission-changing operation",
        "debug" => "log requests to stderr",
        "read-only" => "refuse every write command",
        _ => "",
    }
}

pub(super) fn operation(service: &str, operation: &str, field: &Field) -> String {
    let special = match (service, operation, field.name) {
        ("compute", _, "user-data-file") => {
            "path to a file holding cloud-init user data, at most 64 KiB"
        }
        ("iam", "create-user" | "reset-user-password", "password-file") => {
            "private password input file, or - for stdin (choose this or --secret-file)"
        }
        ("iam", "create-user" | "reset-user-password", "secret-file") => {
            "new private file for a generated password (choose this or --password-file)"
        }
        (_, _, "password-file") => "private file holding the master password, or - for stdin",
        (_, _, "secret-file") => "path to write the new secret to, mode 0600 (required)",
        (_, _, "descending") => "sort known values in descending order",
        ("compute", _, "sort-by") => "sort by name, ram, monthly-price, or unit-price",
        ("network", _, "sort-by") => "sort by name or monthly-price",
        (_, _, "sort-by") => "sort by name, monthly-price, or unit-price",
        ("iam", _, "document-file") => {
            r#"path to a JSON policy document: {"statements": [{"effect": "allow", "actions": [...], "resources": [...]}]}"#
        }
        ("loadbalancer", "create-listener", "allowed-cidrs") => {
            "comma-separated list of IPv4 CIDR prefixes allowed to reach the listener (required)"
        }
        ("loadbalancer", "update-listener", "allowed-cidrs") => {
            "comma-separated list of IPv4 CIDR prefixes allowed to reach the listener"
        }
        ("loadbalancer", _, "certificate-chain-file") => {
            "path to a PEM certificate chain file, leaf-first"
        }
        ("loadbalancer", _, "certificate-file") => "path to a PEM certificate file (required)",
        ("loadbalancer", _, "passphrase-file") => {
            "path to a file holding the private key's passphrase"
        }
        ("loadbalancer", _, "private-key-file") => "path to a PEM private key file",
        ("monitor", _, "in-alarm-channel-id" | "undetermined-channel-id" | "up-channel-id") => {
            "Channel ID; repeat for multiple IDs, or pass an empty value to clear"
        }
        ("storage", "get-bucket-encryption" | "put-bucket-encryption", "bucket") => {
            "bucket name; JSON field BucketName (required)"
        }
        ("storage", "create-s3-key", "service-account-id") => {
            "IAM service account ID to restrict the key to; the key is attached before its secret is written"
        }
        (
            "storage",
            "copy-object" | "delete-object" | "get-object" | "head-object" | "list-objects"
            | "put-object",
            _,
        ) => {
            return storage_object(operation, field);
        }
        _ => return input(field),
    };
    special.to_owned()
}

fn input(field: &Field) -> String {
    let mut help = format!("Input type: {}", field.go_type);
    if field.required {
        help.push_str(REQUIRED);
    }
    if field.go_type.trim_start_matches('*') == "[]string" {
        help.push_str("; Repeat for each value; use --cli-input-json for an empty list");
    }
    help
}

fn storage_object(operation: &str, field: &Field) -> String {
    let description = match field.name {
        "bucket" => "bucket name (required)",
        "key" => "exact UTF-8 object key, at most 1024 bytes (required)",
        "s3-region" => "S3 region: HCM04 or HAN02 (required)",
        "s3-credentials-file" => "private AWS-format S3 credentials file (required)",
        "source-bucket" => "source bucket in the same project and region (required)",
        "source-key" => "exact UTF-8 source key, at most 1024 bytes (required)",
        "transfer-timeout" if matches!(operation, "get-object" | "put-object") => {
            "whole transfer deadline, 1s through 1h"
        }
        "transfer-timeout" => "whole operation deadline, 1s through 1h",
        "replace" if operation == "copy-object" => {
            "permit replacing any current destination; requires --yes"
        }
        "replace" => "replace the object or local destination; requires --yes",
        "body" => "completed regular source file, at most 5000000000 bytes (required)",
        "destination" => "local file in a trusted existing directory (required)",
        "max-download-bytes" => "positive download bound, at most 9223372036854775806",
        "prefix" => "exact UTF-8 key prefix, at most 1024 bytes",
        "delimiter" => "grouping delimiter: empty or /",
        "continuation-token" => "opaque next-page token, at most 8 KiB without controls",
        "max-keys" => "combined object and common-prefix page bound, 1 through 1000",
        _ => return input(field),
    };
    description.to_owned()
}
