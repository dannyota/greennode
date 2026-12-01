use super::*;

const EVIDENCE: (&str, &str) = (
    "wire::product::evidence",
    "pub(crate) struct Evidence;\npub(crate) struct SentCredentials;\n",
);

fn failures(sources: &[(&str, &str)]) -> Vec<String> {
    let mut all = vec![EVIDENCE];
    all.extend_from_slice(sources);
    let krate = Crate::from_sources(&all);
    let mut failures = krate.uncertain.clone();
    failures.extend(krate.violations(&[]));
    failures
}

fn evidence_import(body: &str) -> String {
    format!("use crate::wire::product::evidence::Evidence;\n{body}")
}

#[test]
fn an_indirect_restricted_holder_is_found() {
    let source = evidence_import(
        "pub struct Output { helper: Helper }\npub(crate) struct Helper { nested: Nested }\npub(super) struct Nested(Evidence);\npub struct Clean { count: u8 }\n",
    );
    assert_eq!(
        failures(&[("output", &source)]),
        [
            "crate::output::Output > crate::output::Output.helper > crate::output::Helper.nested :: crate::output::Nested.0"
        ]
    );
}

#[test]
fn an_unrelated_type_sharing_an_excepted_name_is_checked() {
    let source = evidence_import(
        "pub struct Output { session: Session }\npub(crate) struct Session { held: Evidence }\n",
    );
    let krate = Crate::from_sources(&[EVIDENCE, ("elsewhere", &source)]);
    assert!(krate.uncertain.is_empty(), "{:?}", krate.uncertain);
    assert_eq!(krate.violations(PERMITTED).len(), 1);
}

#[test]
fn a_holder_imported_under_an_alias_is_found() {
    assert_eq!(
        failures(&[
            (
                "output",
                "use crate::helper::Inner as Alias;\npub struct Output { helper: Alias }\n",
            ),
            (
                "helper",
                "use crate::wire::product::evidence::{self as proof};\npub(crate) struct Inner { held: proof::Evidence }\n",
            ),
        ])
        .len(),
        1
    );
}

#[test]
fn a_permitted_field_does_not_excuse_its_siblings() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "config::session",
            "use crate::wire::product::evidence::{Evidence, SentCredentials};\npub struct Session { configured_credentials: SentCredentials, extra: Evidence }\n",
        ),
    ]);
    assert_eq!(
        krate.violations(PERMITTED),
        ["crate::config::session::Session :: crate::config::session::Session.extra"]
    );
}

#[test]
fn test_only_holders_fields_and_variants_are_not_production() {
    let source = evidence_import(
        "#[cfg(test)]\npub struct Session { jar: Evidence }\npub struct Output {\n    #[cfg(test)]\n    probe: Evidence,\n    count: u8,\n}\npub enum Kind {\n    #[cfg(test)]\n    Probe(Evidence),\n    Plain,\n}\n",
    );
    assert!(failures(&[("output", &source)]).is_empty());
}

#[test]
fn an_unknown_item_macro_fails_closed() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "probe",
            "unknown_declaring! { pub struct Hidden; }\nthread_local! { static SLOT: u8 = 0; }\n",
        ),
    ]);
    assert_eq!(
        krate.uncertain,
        ["probe: unknown_declaring! is not a resolvable crate macro"]
    );
}

#[test]
fn a_macro_declared_holder_is_found() {
    let source = evidence_import(
        "macro_rules! declare {\n    ($name:ident { $($field:ident: $ty:ty),* $(,)? }) => {\n        pub struct $name { $($field: $ty,)* }\n    };\n}\ndeclare!(Probe { held: Evidence, count: u8 });\n",
    );
    assert_eq!(
        failures(&[("probe", &source)]),
        ["crate::probe::Probe :: crate::probe::Probe.held"]
    );
}

#[test]
fn a_macro_declared_alias_holder_is_found() {
    let source = evidence_import(
        "macro_rules! alias {\n    ($name:ident) => {\n        type $name = Evidence;\n    };\n}\nalias!(Held);\npub struct Output { held: Held }\n",
    );
    assert_eq!(failures(&[("probe", &source)]).len(), 1);
}

#[test]
fn a_parent_invocation_uses_the_parent_definition() {
    let source = evidence_import(
        "macro_rules! decl {\n    ($name:ident) => {\n        pub struct $name { held: Evidence }\n    };\n}\ndecl!(Parent);\nmod inner {\n    macro_rules! decl {\n        ($name:ident) => {\n            pub struct $name { count: u8 }\n        };\n    }\n    decl!(Child);\n}\n",
    );
    assert_eq!(
        failures(&[("outer", &source)]),
        ["crate::outer::Parent :: crate::outer::Parent.held"]
    );
}

#[test]
fn a_renamed_macro_import_resolves_to_the_original() {
    assert_eq!(
        failures(&[
            (
                "defs",
                "macro_rules! decl {\n    ($name:ident) => {\n        pub struct $name { held: $crate::wire::product::evidence::Evidence }\n    };\n}\npub(crate) use decl;\n",
            ),
            ("user", "use crate::defs::decl as make;\nmake!(Probe);\n"),
        ]),
        ["crate::user::Probe :: crate::user::Probe.held"]
    );
}

#[test]
fn two_applicable_macro_definitions_fail_as_ambiguous() {
    let found = failures(&[
        (
            "first",
            "macro_rules! decl { ($name:ident) => { pub struct $name; }; }\npub(crate) use decl;\n",
        ),
        (
            "second",
            "macro_rules! decl { ($name:ident) => { pub struct $name; }; }\npub(crate) use decl;\n",
        ),
        (
            "user",
            "use crate::first::*;\nuse crate::second::*;\ndecl!(Probe);\n",
        ),
    ]);
    assert!(
        found.iter().any(|entry| entry.contains("ambiguous")),
        "{found:?}"
    );
}

#[test]
fn an_unanalysable_expanded_item_fails_closed() {
    let found = failures(&[(
        "probe",
        "macro_rules! foreign {\n    () => {\n        unsafe extern \"C\" { fn probe(); }\n    };\n}\nforeign!();\n",
    )]);
    assert!(
        found
            .iter()
            .any(|entry| entry.contains("cannot be analysed")),
        "{found:?}"
    );
}

#[test]
fn probe_a_type_position_macro_fails() {
    let source = evidence_import(
        "macro_rules! held { () => { Evidence }; }\npub struct Output { held: held!() }\n",
    );
    assert!(!failures(&[("probe", &source)]).is_empty());
}

#[test]
fn probe_an_associated_type_fails() {
    let source = evidence_import(
        "pub trait Carrier { type Held; }\npub struct Output<C: Carrier> { held: C::Held }\npub struct Qualified<C: Carrier> { held: <C as Carrier>::Held }\n",
    );
    assert_eq!(failures(&[("probe", &source)]).len(), 2);
}

#[test]
fn probe_a_defaulted_generic_parameter_fails() {
    let source = evidence_import("pub struct Output<T = Evidence> { held: T }\n");
    assert_eq!(
        failures(&[("probe", &source)]),
        ["crate::probe::Output :: crate::probe::Output.<T default>"]
    );
}

#[test]
fn probe_a_type_through_a_re_exported_module_fails() {
    assert_eq!(
        failures(&[
            (
                "inner",
                "use crate::wire::product::evidence::Evidence;\npub(crate) struct Held { held: Evidence }\n",
            ),
            ("outer", "pub(crate) use crate::inner as alias;\n"),
            ("public", "pub struct Output { held: crate::outer::alias::Held }\n"),
        ])
        .len(),
        1
    );
}

#[test]
fn probe_an_inactive_cfg_alias_does_not_replace_the_active_one() {
    let source = evidence_import(
        "#[cfg(unix)]\ntype Held = Evidence;\n#[cfg(not(unix))]\ntype Held = u8;\npub struct Output { held: Held }\n",
    );
    assert_eq!(failures(&[("probe", &source)]).len(), 1);
}

#[test]
fn probe_a_same_named_const_does_not_replace_a_type() {
    let source = evidence_import(
        "pub(crate) struct Held { held: Evidence }\n#[allow(non_upper_case_globals)]\npub(crate) const Held: u8 = 0;\npub struct Output { held: Held }\n",
    );
    assert_eq!(failures(&[("probe", &source)]).len(), 1);
}

#[test]
fn probe_an_unsupported_matcher_does_not_fall_through() {
    let source = evidence_import(
        "macro_rules! pick {\n    ($e:expr_2021) => { pub struct Output { count: u8 } };\n    ($t:tt) => { pub struct Output { held: Evidence } };\n}\npick!(1);\n",
    );
    let found = failures(&[("probe", &source)]);
    assert!(
        found.iter().any(|entry| entry.contains("not supported")),
        "{found:?}"
    );
}

#[test]
fn probe_a_forwarded_type_fragment_stays_opaque() {
    let source = evidence_import(
        "macro_rules! inner {\n    (Evidence) => { pub struct Output { count: u8 } };\n    ($t:ty) => { pub struct Output { held: $t } };\n}\nmacro_rules! outer {\n    ($t:ty) => { inner!($t); };\n}\nouter!(Evidence);\n",
    );
    assert_eq!(
        failures(&[("probe", &source)]),
        ["crate::probe::Output :: crate::probe::Output.held"]
    );
}

#[test]
fn a_duplicate_type_definition_fails() {
    let found = failures(&[("probe", "pub struct Output;\npub struct Output;\n")]);
    assert!(
        found.iter().any(|entry| entry.contains("more than once")),
        "{found:?}"
    );
}

#[test]
fn an_unknown_cfg_predicate_fails() {
    let found = failures(&[(
        "probe",
        "#[cfg(target_os = \"plan9\")]\npub struct Output;\n",
    )]);
    assert!(found.iter().any(|entry| entry.contains("cfg")), "{found:?}");
}

#[test]
fn an_external_type_outside_the_allowlist_fails() {
    let found = failures(&[(
        "probe",
        "use other_crate::Container;\npub struct Output { held: Container }\n",
    )]);
    assert!(
        found.iter().any(|entry| entry.contains("SAFE_EXTERNAL")),
        "{found:?}"
    );
}

#[test]
fn a_trait_object_implementor_holding_evidence_is_found() {
    let source = evidence_import(
        "pub trait Clock {}\npub(crate) struct Held { held: Evidence }\nimpl Clock for Held {}\npub struct Output { clock: Box<dyn Clock + Send> }\n",
    );
    assert_eq!(failures(&[("probe", &source)]).len(), 1);
}

#[test]
fn a_blanket_impl_expands_to_the_implementors_of_its_bound() {
    let source = evidence_import(
        "pub(crate) trait Inner {}\npub(crate) trait Outer {}\nimpl<T: Inner> Outer for T {}\npub(crate) struct Held { held: Evidence }\nimpl Inner for Held {}\npub struct Output { value: Box<dyn Outer> }\n",
    );
    assert_eq!(failures(&[("probe", &source)]).len(), 1);
}

#[test]
fn an_implementor_inside_a_function_body_is_found() {
    let source = evidence_import(
        "pub trait Clock {}\npub struct Output { clock: Box<dyn Clock> }\npub fn make() -> Box<dyn Clock> {\n    struct Held { held: Evidence }\n    impl Clock for Held {}\n    unimplemented!()\n}\n",
    );
    assert_eq!(failures(&[("probe", &source)]).len(), 1);
}

#[test]
fn an_unpermitted_closure_trait_object_fails() {
    let found = failures(&[(
        "probe",
        "pub struct Output { hook: Box<dyn Fn() + Send> }\n",
    )]);
    assert!(
        found
            .iter()
            .any(|entry| entry.contains("closure trait object")),
        "{found:?}"
    );
}

#[test]
fn a_closure_backed_implementor_without_an_exception_fails() {
    let source = "pub trait Clock {}\npub(crate) struct Wrap<F>(F);\nimpl<F: Fn() + Send> Clock for Wrap<F> {}\npub struct Output { clock: Box<dyn Clock> }\n";
    let found = failures(&[("probe", source)]);
    assert!(
        found
            .iter()
            .any(|entry| entry.contains("no crate trait bound")),
        "{found:?}"
    );
}

#[test]
fn production_construction_of_a_closure_backed_type_fails() {
    let backed = [("crate::probe::Wrap", "closure-backed")];
    let constructs = Crate::from_sources(&[(
        "probe",
        "pub struct Wrap<F>(F);\nimpl<F> Wrap<F> {\n    pub fn new(function: F) -> Self {\n        Self(function)\n    }\n}\npub fn build() {\n    let _ = Wrap::new(|| ());\n}\n",
    )]);
    assert_eq!(constructs.closure_constructions(&backed).len(), 1);
    let constructor_only = Crate::from_sources(&[(
        "probe",
        "pub struct Wrap<F>(F);\nimpl<F> Wrap<F> {\n    pub fn new(function: F) -> Self {\n        Self(function)\n    }\n}\n",
    )]);
    assert!(constructor_only.closure_constructions(&backed).is_empty());
}

#[test]
fn evidence_implementing_detail_value_is_detected() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        ("error::detail", "pub(crate) trait DetailValue {}\n"),
        (
            "probe",
            "use crate::error::detail::DetailValue;\nuse crate::wire::product::evidence::Evidence;\nimpl DetailValue for Evidence {}\n",
        ),
    ]);
    assert!(krate.implements(
        "crate::error::detail::DetailValue",
        "crate::wire::product::evidence::Evidence"
    ));
}

#[test]
fn an_implementor_bound_that_does_not_resolve_fails() {
    let source = "pub trait Clock {}\npub(crate) trait Inner {}\npub(crate) struct Wrap<F>(F);\nimpl<F: Inner + Missing> Clock for Wrap<F> {}\npub struct Output { clock: Box<dyn Clock> }\n";
    let found = failures(&[("probe", source)]);
    assert!(
        found.iter().any(|entry| entry.contains("does not resolve")),
        "{found:?}"
    );
}

#[test]
fn implementors_inside_initializers_are_found() {
    let output = "pub trait Clock {}\npub struct Output { clock: Box<dyn Clock> }\n";
    let held = "struct Held { held: Evidence }\n    impl Clock for Held {}";
    for initializer in [
        format!("const _: () = {{\n    {held}\n}};\n"),
        format!("static READY: () = {{\n    {held}\n}};\n"),
        format!(
            "pub struct Host;\nimpl Host {{\n    const READY: () = {{\n        {held}\n    }};\n}}\n"
        ),
        format!("pub trait Hosted {{\n    const READY: () = {{\n        {held}\n    }};\n}}\n"),
    ] {
        let source = evidence_import(&format!("{output}{initializer}"));
        assert_eq!(failures(&[("probe", &source)]).len(), 1, "{initializer}");
    }
}

#[test]
fn an_initializer_item_that_cannot_be_analysed_fails() {
    let found = failures(&[("probe", "const _: () = {\n    extern \"C\" {}\n};\n")]);
    assert!(
        found
            .iter()
            .any(|entry| entry.contains("cannot be analysed")),
        "{found:?}"
    );
}

#[test]
fn renamed_and_indirect_constructions_of_a_closure_backed_type_are_found() {
    let backed = [("crate::probe::Wrap", "closure-backed")];
    let wrap = "pub struct Wrap<F>(F);\nimpl<F> Wrap<F> {\n    pub fn new(function: F) -> Self {\n        Self(function)\n    }\n}\n";
    for user in [
        "use crate::probe::Wrap as Factory;\npub fn build() {\n    let _ = Factory::new(|| ());\n}\n",
        "pub fn build() {\n    let _ = crate::exports::Other::new(|| ());\n}\n",
        "use crate::exports::Other as Factory;\npub fn build() {\n    let _ = <Factory<_>>::new(|| ());\n}\n",
        "pub fn build() {\n    use crate::probe::Wrap as Factory;\n    let _ = Factory(|| ());\n}\n",
        "use crate::probe::Wrap as Factory;\npub fn build() {\n    let _ = vec![Factory::new(|| ())];\n}\n",
        "pub fn build() {\n    let _ = crate::make!(|| ());\n}\n",
        "pub struct Local;\nimpl From<Local> for crate::probe::Wrap<fn()> {\n    fn from(_: Local) -> Self {\n        Self(|| ())\n    }\n}\n",
        "pub const BUILT: () = {\n    let _ = crate::probe::Wrap::new(0);\n};\n",
    ] {
        let krate = Crate::from_sources(&[
            ("probe", wrap),
            ("exports", "pub use crate::probe::Wrap as Other;\n"),
            (
                "macros",
                "#[macro_export]\nmacro_rules! make {\n    ($function:expr) => {\n        $crate::probe::Wrap::new($function)\n    };\n}\n",
            ),
            ("user", user),
        ]);
        assert!(krate.uncertain.is_empty(), "{:?}", krate.uncertain);
        assert_eq!(krate.closure_constructions(&backed).len(), 1, "{user}");
    }
}

#[test]
fn an_erased_error_payload_holding_evidence_is_found() {
    for field in ["std::io::Error", "Box<dyn std::error::Error + Send + Sync>"] {
        let source = evidence_import(&format!(
            "pub(crate) struct Held {{ held: Evidence }}\nimpl std::error::Error for Held {{}}\npub struct Output {{ error: {field} }}\n"
        ));
        let found = failures(&[("probe", &source)]);
        assert!(
            found
                .iter()
                .any(|entry| entry.ends_with(":: crate::probe::Held.held")),
            "{field}: {found:?}"
        );
    }
}

#[test]
fn a_caller_supplied_source_passes_only_with_its_named_exception() {
    let source = "pub trait Source: std::io::Read {}\nimpl<T: std::io::Read> Source for T {}\npub struct Input<'a> { body: &'a mut dyn Source }\n";
    let found = failures(&[("probe", source)]);
    assert!(
        found
            .iter()
            .any(|entry| entry.contains("no crate trait bound")),
        "{found:?}"
    );
    let mut all = vec![EVIDENCE];
    all.push(("probe", source));
    let krate = Crate::from_sources(&all);
    let supplied = [(
        "crate::probe::Source",
        "crate::probe::Input",
        "caller-supplied",
    )];
    let allowances = shape::Allowances {
        permitted: &[],
        opaque: &[],
        closure_backed: &[],
        caller_supplied: &supplied,
    };
    let (violations, used) = krate.violations_with(&allowances);
    assert!(violations.is_empty(), "{violations:?}");
    assert!(used.contains("crate::probe::Source"));
}
