use super::*;

#[test]
fn an_indirect_restricted_holder_is_found() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "output",
            "use crate::wire::product::evidence::Evidence;\npub struct Output { helper: Helper }\npub(crate) struct Helper { nested: Nested }\npub(super) struct Nested(Evidence);\npub struct Clean { count: u8 }\n",
        ),
    ]);
    assert_eq!(
        krate.violations(&[]),
        [
            "crate::output::Output > crate::output::Output.helper > crate::output::Helper.nested :: crate::output::Nested.0"
        ]
    );
}

#[test]
fn an_unrelated_type_sharing_an_excepted_name_is_checked() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "elsewhere",
            "use crate::wire::product::evidence::Evidence;\npub struct Output { session: Session }\npub(crate) struct Session { held: Evidence }\n",
        ),
    ]);
    assert_eq!(krate.violations(PERMITTED).len(), 1);
}

#[test]
fn a_holder_imported_under_an_alias_is_found() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "output",
            "use crate::helper::Inner as Alias;\npub struct Output { helper: Alias }\n",
        ),
        (
            "helper",
            "use crate::wire::product::evidence::{self as proof};\npub(crate) struct Inner { held: proof::Evidence }\n",
        ),
    ]);
    assert_eq!(krate.violations(&[]).len(), 1);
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
fn a_test_only_holder_is_not_production() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "signin",
            "use crate::wire::product::evidence::SentCredentials;\n#[cfg(test)]\npub struct Session { jar: SentCredentials }\n",
        ),
    ]);
    assert!(krate.violations(&[]).is_empty());
}

#[test]
fn a_macro_declared_holder_is_found() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "probe",
            "use crate::wire::product::evidence::Evidence;\nmacro_rules! declare {\n    ($name:ident { $($field:ident: $ty:ty),* $(,)? }) => {\n        pub struct $name { $($field: $ty,)* }\n    };\n}\ndeclare!(Probe { held: Evidence, count: u8 });\n",
        ),
    ]);
    assert_eq!(
        krate.violations(&[]),
        ["crate::probe::Probe :: crate::probe::Probe.held"]
    );
}

#[test]
fn test_only_fields_and_variants_are_not_production() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "output",
            "use crate::wire::product::evidence::Evidence;\npub struct Output {\n    #[cfg(test)]\n    probe: Evidence,\n    count: u8,\n}\npub enum Kind {\n    #[cfg(test)]\n    Probe(Evidence),\n    Plain,\n}\n",
        ),
    ]);
    assert!(krate.violations(&[]).is_empty());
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
fn a_macro_declared_alias_holder_is_found() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "probe",
            "use crate::wire::product::evidence::Evidence;\nmacro_rules! alias {\n    ($name:ident) => {\n        type $name = Evidence;\n    };\n}\nalias!(Held);\npub struct Output { held: Held }\n",
        ),
    ]);
    assert!(krate.uncertain.is_empty(), "{:?}", krate.uncertain);
    assert_eq!(krate.violations(&[]).len(), 1);
}

#[test]
fn a_parent_invocation_uses_the_parent_definition() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "outer",
            "use crate::wire::product::evidence::Evidence;\nmacro_rules! decl {\n    ($name:ident) => {\n        pub struct $name { held: Evidence }\n    };\n}\ndecl!(Parent);\nmod inner {\n    macro_rules! decl {\n        ($name:ident) => {\n            pub struct $name { count: u8 }\n        };\n    }\n    decl!(Child);\n}\n",
        ),
    ]);
    assert!(krate.uncertain.is_empty(), "{:?}", krate.uncertain);
    assert_eq!(
        krate.violations(&[]),
        ["crate::outer::Parent :: crate::outer::Parent.held"]
    );
}

#[test]
fn a_renamed_macro_import_resolves_to_the_original() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "defs",
            "macro_rules! decl {\n    ($name:ident) => {\n        pub struct $name { held: $crate::wire::product::evidence::Evidence }\n    };\n}\npub(crate) use decl;\n",
        ),
        ("user", "use crate::defs::decl as make;\nmake!(Probe);\n"),
    ]);
    assert!(krate.uncertain.is_empty(), "{:?}", krate.uncertain);
    assert_eq!(krate.violations(&[]).len(), 1);
}

#[test]
fn two_applicable_macro_definitions_fail_as_ambiguous() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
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
        krate
            .uncertain
            .iter()
            .any(|entry| entry.contains("ambiguous")),
        "{:?}",
        krate.uncertain
    );
}

#[test]
fn an_unanalysable_expanded_item_fails_closed() {
    let krate = Crate::from_sources(&[
        EVIDENCE,
        (
            "probe",
            "macro_rules! foreign {\n    () => {\n        unsafe extern \"C\" { fn probe(); }\n    };\n}\nforeign!();\n",
        ),
    ]);
    assert!(
        krate
            .uncertain
            .iter()
            .any(|entry| entry.contains("cannot be analysed")),
        "{:?}",
        krate.uncertain
    );
}
