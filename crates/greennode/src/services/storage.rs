use greennode_sdk::storage::{Client, ListProjectsInput, ListRegionsInput, ListS3KeysInput};

use crate::cli::dispatch;
use crate::cli::input::{InputDescriptor, InputError, InputField, Requirement};
use crate::cli::op::{Field, Handler, InheritedBinding, Kind, Operation, Service};

const fn field(name: &'static str, go_type: &'static str, required: bool) -> Field {
    Field {
        name,
        go_type,
        required,
    }
}

const REGION: Field = field("Region", "string", false);
const PROJECT: InheritedBinding = InheritedBinding {
    flag: field("project-id", "string", true),
    input_field: "ProjectID",
};

const fn descriptor<T: 'static>(
    defaults: fn() -> T,
    fields: &'static [InputField<T>],
) -> InputDescriptor<T> {
    InputDescriptor {
        defaults,
        fields,
        allow_json: true,
        allow_query: true,
        project_binding: None,
        pre_guard: Some(|_, json| {
            if json == Some("file://") {
                return Err(InputError("--cli-input-json: cannot open file"));
            }
            Ok(())
        }),
        guard: None,
    }
}

macro_rules! region {
    () => {
        InputField {
            json_name: "Region",
            flag: None,
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                input.region = value.as_str().ok_or(())?.to_owned();
                Ok(())
            }),
            set_flag: None,
            requirement: Requirement::Optional,
        }
    };
}

const REGIONS: InputDescriptor<ListRegionsInput> = descriptor(ListRegionsInput::default, &[]);
const PROJECTS: InputDescriptor<ListProjectsInput> =
    descriptor(ListProjectsInput::default, &[region!()]);
const KEYS: InputDescriptor<ListS3KeysInput> = InputDescriptor {
    project_binding: Some(("ProjectID", |input, value| {
        input.project_id = value.to_owned()
    })),
    ..descriptor(
        || ListS3KeysInput::new(""),
        &[
            region!(),
            InputField {
                json_name: "ProjectID",
                flag: None,
                secret: false,
                nullable: false,
                set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                    input.project_id = value.as_str().ok_or(())?.to_owned();
                    Ok(())
                }),
                set_flag: None,
                requirement: Requirement::Nonzero(|input| !input.project_id.is_empty()),
            },
        ],
    )
};

macro_rules! read {
    ($name:literal, $sdk:literal, $help:literal, $method:ident, $input:ident, $flags:expr, $json:expr, $bindings:expr, $notes:expr) => {
        Operation {
            name: $name,
            sdk_operation: $sdk,
            short_help: $help,
            example: None,
            presence_required_fields: &[],
            inherited_bindings: $bindings,
            kind: Kind::Read,
            flags: $flags,
            json_fields: $json,
            extra_flags: &[],
            notes: $notes,
            handler: Some(Handler::new(&$input, |operation, matches, invocation| {
                Box::pin(dispatch::management(
                    invocation,
                    operation,
                    matches,
                    &$input,
                    |ctx, config, input| {
                        Box::pin(async move {
                            let result = Client::new(config).$method(ctx, input.clone()).await;
                            dispatch::project_result(result, std::convert::identity)
                        })
                    },
                ))
            })),
        }
    };
}

mod auto_renew;
mod buckets;
mod catalog;
mod keys;
mod objects;
mod projects;

const RULES: [crate::cli::errors::Rule; projects::RULES.len() + objects::RULES.len()] = {
    let mut combined = [projects::RULES[0]; projects::RULES.len() + objects::RULES.len()];
    let mut index = 0;
    while index < projects::RULES.len() {
        combined[index] = projects::RULES[index];
        index += 1;
    }
    while index < combined.len() {
        combined[index] = objects::RULES[index - projects::RULES.len()];
        index += 1;
    }
    combined
};

pub(super) const SERVICE: Service = Service {
    name: "storage",
    short_help: "vStorage regions, projects, and buckets",
    notes: &[],
    error_rules: &RULES,
    operations: &[
        objects::LIST,
        objects::HEAD,
        objects::GET,
        objects::PUT,
        objects::COPY,
        objects::DELETE,
        buckets::LIST,
        buckets::GET,
        buckets::CREATE,
        buckets::DELETE,
        buckets::GET_CORS,
        buckets::PUT_CORS,
        buckets::DELETE_CORS,
        buckets::GET_POLICY,
        buckets::PUT_POLICY,
        buckets::DELETE_POLICY,
        buckets::GET_ENCRYPTION,
        buckets::PUT_ENCRYPTION,
        buckets::GET_VERSIONING,
        buckets::PUT_VERSIONING,
        keys::ATTACH,
        keys::CREATE,
        keys::DELETE,
        keys::DETACH,
        keys::PRINCIPAL,
        projects::CREATE,
        projects::DELETE,
        auto_renew::GET,
        auto_renew::PUT,
        catalog::LIST_TYPES,
        catalog::LIST_PRICES,
        catalog::QUOTE_PROJECT,
        read!(
            "list-projects",
            "storage.ListProjects",
            "List projects",
            list_projects,
            PROJECTS,
            &[],
            &[REGION],
            &[],
            &[
                "`Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`. A vStorage project is a paid package, so the list is empty until one is bought with create-project or in the console. Its `ID` is the value for `--project-id` in the bucket commands."
            ]
        ),
        read!(
            "list-regions",
            "storage.ListRegions",
            "List regions",
            list_regions,
            REGIONS,
            &[],
            &[],
            &[],
            &["Lists the regions vStorage serves, with their S3 hosts. Needs no project."]
        ),
        read!(
            "list-s3-keys",
            "storage.ListS3Keys",
            "List S3 keys",
            list_s3_keys,
            KEYS,
            &[],
            &[REGION],
            &[PROJECT],
            &[
                "`--project-id` is the global flag and takes a vStorage project ID from list-projects, not the account's vServer project: the environment variable and the profile setting do not fill it. Give it as --project-id or as ProjectID in --cli-input-json; the command exits 2 without either. `Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`. Lists the project's keys by `UserKeyID` and `AccessKey`. No secret is listed or printed. A key not attached to a service account has the rights of the IAM user that made it on every bucket of the project. Make keys only with an IAM user scoped to vStorage. A project holds at most ten keys."
            ]
        ),
    ],
};
