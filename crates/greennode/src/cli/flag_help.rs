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
