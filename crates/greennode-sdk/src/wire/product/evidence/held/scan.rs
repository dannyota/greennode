use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

mod body;
mod cfg;
mod expand;
mod load;
mod macros;
#[cfg(test)]
mod regressions;
mod resolve;
mod shape;
mod traits;

const TARGETS: &[&str] = &[
    "crate::wire::product::evidence::Evidence",
    "crate::wire::product::evidence::SentCredentials",
];

type Permitted = (&'static str, &'static str, &'static str);

const FAILURE_RULE: &str = "the evidence scan is a strict allowlist and fails closed: under every build configuration, every type reachable from a public item must resolve in the type namespace to exactly one fully analysed crate definition or to a SAFE_EXTERNAL entry; every item macro must resolve to exactly one crate definition and expand with fully supported matchers; anything unresolved, ambiguous, conditional on an unknown cfg, multiply defined, or of a construct the scan does not analyse fails";

const NON_DECLARING: &[(&str, &str)] = &[
    ("thread_local", "declares thread-local statics, not types"),
    (
        "tokio::task_local",
        "declares task-local statics, not types",
    ),
];

const PERMITTED: &[Permitted] = &[
    (
        "crate::wire::product::evidence::held::HeldEvidence",
        "0",
        "the detached, fail-closed redaction copy that public values hold",
    ),
    (
        "crate::config::session::Session",
        "configured_credentials",
        "the client's configured credentials, owned by configuration rather than an operation scope",
    ),
    (
        "crate::monitor::quota::writes::state::Attempt",
        "evidence",
        "the monitor quota ledger's detached evidence for reconciling an unconfirmed order",
    ),
];

const OPAQUE_PERMITTED: &[Permitted] = &[
    (
        "crate::testing::VolumeConfirmationHook",
        "=",
        "a test-support-only hook supplied by test code; it exists only under the test-support feature",
    ),
    (
        "crate::wire::product::evidence::matcher::State",
        "reservation",
        "a test-support-only fault-injection hook; the field exists only under cfg(test) or the test-support feature",
    ),
];

const CLOSURE_BACKED: &[(&str, &str)] = &[
    (
        "crate::config::auth::TotpFn",
        "Evidence and SentCredentials are crate-private, so only crate code could build such a closure, and production crate code builds none",
    ),
    (
        "crate::testing::advancing_clock::Clock",
        "Evidence and SentCredentials are crate-private, so only crate code could build such a closure, and production crate code builds none",
    ),
];

const CALLER_SUPPLIED: &[(&str, &str, &str)] = &[(
    "crate::storage::object::models::ObjectSource",
    "crate::storage::object::models::PutObjectInput",
    "a caller-supplied upload source: Evidence and SentCredentials are crate-private, so only crate code could build one that holds them, and production crate code builds no PutObjectInput",
)];

const ERASED_EXTERNAL: &[(&str, &str)] = &[("std::io::Error", "std::error::Error")];

const SAFE_EXTERNAL: &[(&str, &str)] = &[
    (
        "std::io::Error",
        "an external error whose custom payload is a boxed std::error::Error; ERASED_EXTERNAL analyses every crate implementor of that trait",
    ),
    (
        "http::HeaderMap",
        "an external header map; written without arguments it holds http::HeaderValue, and any arguments given are analysed",
    ),
    (
        "hyper::body::Frame",
        "an external container; its generic arguments are analysed",
    ),
    (
        "tokio::sync::mpsc::Receiver",
        "an external container; its generic arguments are analysed",
    ),
    (
        "tokio::task::JoinHandle",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::sync::atomic::AtomicU64",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "http::uri::Authority",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "hyper::body::Incoming",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "std::boxed::Box",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::collections::BTreeMap",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::collections::BTreeSet",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::collections::HashMap",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::option::Option",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::result::Result",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::sync::Arc",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::sync::Mutex",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::sync::OnceLock",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::sync::RwLock",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::sync::Weak",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::thread::JoinHandle",
        "an external container; its generic arguments are analysed",
    ),
    (
        "std::vec::Vec",
        "an external container; its generic arguments are analysed",
    ),
    (
        "tokio::sync::Mutex",
        "an external container; its generic arguments are analysed",
    ),
    (
        "tokio::sync::oneshot::Receiver",
        "an external container; its generic arguments are analysed",
    ),
    (
        "tokio::sync::oneshot::Sender",
        "an external container; its generic arguments are analysed",
    ),
    (
        "tokio::sync::watch::Receiver",
        "an external container; its generic arguments are analysed",
    ),
    (
        "tokio::sync::watch::Sender",
        "an external container; its generic arguments are analysed",
    ),
    (
        "zeroize::Zeroizing",
        "an external container; its generic arguments are analysed",
    ),
    (
        "http_body_util::Full",
        "an external container; its generic arguments are analysed",
    ),
    (
        "hyper_rustls::HttpsConnector",
        "an external container; its generic arguments are analysed",
    ),
    (
        "hyper_util::client::legacy::Client",
        "an external container; its generic arguments are analysed",
    ),
    (
        "bytes::Bytes",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "http::Method",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "http::StatusCode",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "hyper_util::client::legacy::connect::HttpConnector",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "rustls::Error",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "rustls::pki_types::CertificateDer",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "serde_json::Value",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "serde_json::value::RawValue",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "std::net::SocketAddr",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "std::path::PathBuf",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "std::string::String",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "std::sync::atomic::AtomicBool",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "std::sync::atomic::AtomicUsize",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "std::time::Duration",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "time::OffsetDateTime",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "tokio::time::Instant",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
    (
        "url::Url",
        "an external value type with no generic arguments, so it cannot hold a crate type",
    ),
];

#[derive(Clone, Copy, Debug)]
struct Config {
    platform: &'static str,
    test_support: bool,
    debug: bool,
}

fn configs() -> Vec<Config> {
    let mut out = Vec::new();
    for platform in ["unix", "windows", "other"] {
        for test_support in [false, true] {
            for debug in [false, true] {
                out.push(Config {
                    platform,
                    test_support,
                    debug,
                });
            }
        }
    }
    out
}

#[derive(Default)]
struct Module {
    imports: BTreeMap<String, Vec<Vec<String>>>,
    globs: Vec<Vec<String>>,
}

struct TypeDef {
    module: String,
    public: bool,
    params: Vec<String>,
    fields: Vec<(String, shape::Shape)>,
}

struct Crate {
    config: Config,
    modules: BTreeMap<String, Module>,
    types: BTreeMap<String, TypeDef>,
    values: Vec<(String, TypeDef)>,
    rules: Vec<Rules>,
    macro_sources: Vec<(String, proc_macro2::TokenStream)>,
    exports: BTreeMap<(String, String), usize>,
    pending: Vec<Pending>,
    overrides: Option<std::collections::VecDeque<proc_macro2::TokenStream>>,
    uncertain: Vec<String>,
    traits: BTreeSet<String>,
    impls: Vec<traits::ImplDef>,
    bodies: Vec<body::BodyRecord>,
    locals: BTreeMap<String, usize>,
}

type Scope = std::rc::Rc<Vec<(String, usize)>>;

struct Pending {
    module: String,
    path: Vec<String>,
    tokens: proc_macro2::TokenStream,
    textual: Option<usize>,
    scope: Scope,
}

type Rules = std::rc::Rc<Vec<expand::Rule>>;

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn child(module: &str, name: &str) -> String {
    if module.is_empty() {
        name.to_owned()
    } else {
        format!("{module}::{name}")
    }
}

fn full(module: &str, name: &str) -> String {
    format!("crate::{}", child(module, name))
}

fn split(module: &str) -> Vec<String> {
    module
        .split("::")
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect()
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

const DETAIL_VALUE: &str = "crate::error::detail::DetailValue";

fn scan(config: Config) -> (Vec<String>, BTreeSet<String>) {
    let krate = Crate::load(&root(), config);
    let allowances = shape::Allowances {
        permitted: PERMITTED,
        opaque: OPAQUE_PERMITTED,
        closure_backed: CLOSURE_BACKED,
        caller_supplied: CALLER_SUPPLIED,
    };
    let (violations, used) = krate.violations_with(&allowances);
    let mut failures: Vec<String> = krate.uncertain.iter().chain(&violations).cloned().collect();
    for target in TARGETS {
        if krate.implements(DETAIL_VALUE, target) {
            failures.push(format!("{target} implements {DETAIL_VALUE}"));
        }
    }
    if !config.test_support {
        failures.extend(krate.closure_constructions(CLOSURE_BACKED));
        let holders: Vec<(&str, &str)> = CALLER_SUPPLIED
            .iter()
            .map(|(_, holder, reason)| (*holder, *reason))
            .collect();
        failures.extend(krate.closure_constructions(&holders));
        for (owner, field, _) in OPAQUE_PERMITTED {
            let present = krate
                .types
                .get(*owner)
                .is_some_and(|definition| definition.fields.iter().any(|(slot, _)| slot == field));
            if present {
                failures.push(format!(
                    "{owner}.{field} exists outside test-support builds"
                ));
            }
        }
    }
    let mut needed: BTreeSet<String> = used;
    for (owner, field, _) in PERMITTED {
        let others: Vec<_> = PERMITTED
            .iter()
            .copied()
            .filter(|(other, slot, _)| (other, slot) != (owner, field))
            .collect();
        if krate
            .violations(&others)
            .iter()
            .any(|violation| violation.ends_with(&format!(":: {owner}.{field}")))
        {
            needed.insert(format!("{owner}.{field}"));
        }
    }
    (
        failures
            .into_iter()
            .map(|found| format!("{config:?}: {found}"))
            .collect(),
        needed,
    )
}

#[test]
fn public_types_hold_only_detached_redaction_evidence() {
    let mut failures = Vec::new();
    let mut needed = BTreeSet::new();
    let results: Vec<_> = std::thread::scope(|threads| {
        let handles: Vec<_> = configs()
            .into_iter()
            .map(|config| threads.spawn(move || scan(config)))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });
    for (found, used) in results {
        failures.extend(found);
        needed.extend(used);
    }
    assert!(failures.is_empty(), "{FAILURE_RULE}: {failures:#?}");
    for (owner, field, reason) in PERMITTED.iter().chain(OPAQUE_PERMITTED) {
        assert!(!reason.is_empty());
        assert!(
            needed.contains(&format!("{owner}.{field}")),
            "{owner}.{field}"
        );
    }
    for (path, reason) in CLOSURE_BACKED {
        assert!(!reason.is_empty());
        assert!(needed.contains(*path), "{path}");
    }
    for (path, _, reason) in CALLER_SUPPLIED {
        assert!(!reason.is_empty());
        assert!(needed.contains(*path), "{path}");
    }
    for (path, reason) in SAFE_EXTERNAL {
        assert!(!reason.is_empty(), "{path}");
    }
    for (path, _) in ERASED_EXTERNAL {
        assert!(SAFE_EXTERNAL.iter().any(|(safe, _)| safe == path), "{path}");
    }
}

#[test]
fn macro_declared_types_are_in_the_inventory() {
    let krate = Crate::load(&root(), configs()[0]);
    assert!(
        krate
            .types
            .keys()
            .any(|path| path.ends_with("::GetCallerIdentityOutput"))
    );
}
