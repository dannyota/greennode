use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use syn::visit::Visit;

mod expand;

const TARGETS: &[&str] = &[
    "crate::wire::product::evidence::Evidence",
    "crate::wire::product::evidence::SentCredentials",
];

type Permitted = (&'static str, &'static str, &'static str);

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

#[derive(Default)]
struct Module {
    imports: BTreeMap<String, Vec<Vec<String>>>,
    globs: Vec<Vec<String>>,
}

struct Definition {
    module: String,
    public: bool,
    fields: Vec<(String, Vec<Vec<String>>)>,
}

#[derive(Default)]
struct Crate {
    modules: BTreeMap<String, Module>,
    definitions: BTreeMap<String, Definition>,
    resolved: std::cell::RefCell<Resolved>,
    macros: BTreeMap<String, Vec<(String, Rules)>>,
    pending: Vec<(String, Vec<String>, proc_macro2::TokenStream)>,
    unexpanded: Vec<String>,
}

type Resolved = BTreeMap<(String, Vec<String>), Option<String>>;

type Rules = std::rc::Rc<Vec<expand::Rule>>;

struct Paths(Vec<Vec<String>>);

impl<'ast> Visit<'ast> for Paths {
    fn visit_type_path(&mut self, node: &'ast syn::TypePath) {
        self.0.push(
            node.path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect(),
        );
        syn::visit::visit_type_path(self, node);
    }
}

fn type_paths(ty: &syn::Type) -> Vec<Vec<String>> {
    let mut paths = Paths(Vec::new());
    paths.visit_type(ty);
    paths.0
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Ident>()
                .is_ok_and(|ident| ident == "test")
    })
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

fn fields(fields: &syn::Fields, prefix: &str) -> Vec<(String, Vec<Vec<String>>)> {
    fields
        .iter()
        .enumerate()
        .filter(|(_, field)| !test_only(&field.attrs))
        .map(|(index, field)| {
            let name = field
                .ident
                .as_ref()
                .map_or_else(|| index.to_string(), ToString::to_string);
            (format!("{prefix}{name}"), type_paths(&field.ty))
        })
        .collect()
}

fn uses(tree: &syn::UseTree, prefix: &mut Vec<String>, module: &mut Module) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            uses(&path.tree, prefix, module);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            let ident = name.ident.to_string();
            if ident != "self" {
                let mut target = prefix.clone();
                target.push(ident.clone());
                module.imports.entry(ident).or_default().push(target);
            } else if let Some(last) = prefix.last() {
                module
                    .imports
                    .entry(last.clone())
                    .or_default()
                    .push(prefix.clone());
            }
        }
        syn::UseTree::Rename(rename) => {
            let mut target = prefix.clone();
            if rename.ident != "self" {
                target.push(rename.ident.to_string());
            }
            module
                .imports
                .entry(rename.rename.to_string())
                .or_default()
                .push(target);
        }
        syn::UseTree::Glob(_) => module.globs.push(prefix.clone()),
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                uses(tree, prefix, module);
            }
        }
    }
}

impl Crate {
    fn load(root: &Path) -> Self {
        let mut krate = Self::default();
        let source = std::fs::read_to_string(root.join("lib.rs")).unwrap();
        let file = syn::parse_file(&source).unwrap();
        krate.items("", (root, root), &file.items);
        krate.expand_macros();
        krate
    }

    fn from_sources(sources: &[(&str, &str)]) -> Self {
        let mut krate = Self::default();
        for (module, source) in sources {
            let file = syn::parse_file(source).unwrap();
            krate.items(module, (Path::new(""), Path::new("")), &file.items);
        }
        krate.expand_macros();
        krate
    }

    fn rules_for(&self, module: &str, path: &[String]) -> Option<Rules> {
        let candidates = self.macros.get(path.last()?)?;
        if let [(_, rules)] = candidates.as_slice() {
            return Some(rules.clone());
        }
        let scopes: Vec<String> = match path {
            [name] => {
                let imported: Vec<String> = self
                    .modules
                    .get(module)
                    .and_then(|current| current.imports.get(name))
                    .into_iter()
                    .flatten()
                    .filter(|target| target.len() > 1)
                    .filter_map(|target| self.base(module, &target[..target.len() - 1], 0))
                    .map(|scope| scope.join("::"))
                    .collect();
                if imported.is_empty() {
                    vec![module.to_owned()]
                } else {
                    imported
                }
            }
            _ => vec![self.base(module, &path[..path.len() - 1], 0)?.join("::")],
        };
        scopes.iter().find_map(|scope| {
            candidates
                .iter()
                .filter(|(defined, _)| {
                    defined == scope
                        || defined.is_empty()
                        || scope.starts_with(&format!("{defined}::"))
                        || defined.starts_with(&format!("{scope}::"))
                })
                .max_by_key(|(defined, _)| defined.len())
                .map(|(_, rules)| rules.clone())
        })
    }

    fn declares(&self, name: &str, visiting: &mut BTreeSet<String>) -> bool {
        if !visiting.insert(name.to_owned()) {
            return false;
        }
        self.macros
            .get(name)
            .into_iter()
            .flatten()
            .any(|(_, rules)| {
                let (declares, invoked) = expand::invoked(rules);
                declares
                    || invoked.iter().any(|other| {
                        self.macros.contains_key(other) && self.declares(other, visiting)
                    })
            })
    }

    fn expand_macros(&mut self) {
        for _ in 0..16 {
            let pending = std::mem::take(&mut self.pending);
            if pending.is_empty() {
                return;
            }
            for (module, path, tokens) in pending {
                let joined = path.join("::");
                if NON_DECLARING.iter().any(|(name, _)| *name == joined) {
                    continue;
                }
                let Some(rules) = self.rules_for(&module, &path) else {
                    self.unexpanded.push(format!(
                        "{module}: {joined}! is not a resolvable crate macro"
                    ));
                    continue;
                };
                if !path
                    .last()
                    .is_some_and(|name| self.declares(name, &mut BTreeSet::new()))
                {
                    continue;
                }
                match expand::expand(&rules, tokens)
                    .and_then(|tokens| syn::parse2::<syn::File>(tokens).ok())
                {
                    Some(file) => {
                        self.items(&module, (Path::new(""), Path::new("")), &file.items);
                    }
                    None => self
                        .unexpanded
                        .push(format!("{module}: {joined}! could not be expanded")),
                }
            }
        }
        for (module, path, _) in std::mem::take(&mut self.pending) {
            self.unexpanded
                .push(format!("{module}: {}! nests too deeply", path.join("::")));
        }
    }

    fn file(
        &mut self,
        module: &str,
        (dir, own): (&Path, &Path),
        name: &str,
        attrs: &[syn::Attribute],
    ) {
        let explicit = attrs.iter().find_map(|attr| match &attr.meta {
            syn::Meta::NameValue(value) if value.path.is_ident("path") => match &value.value {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(path),
                    ..
                }) => Some(own.join(path.value())),
                _ => None,
            },
            _ => None,
        });
        let path = explicit.unwrap_or_else(|| {
            let flat = dir.join(format!("{name}.rs"));
            if flat.exists() {
                flat
            } else {
                dir.join(name).join("mod.rs")
            }
        });
        let source =
            std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path:?}: {error}"));
        let file = syn::parse_file(&source).unwrap_or_else(|error| panic!("{path:?}: {error}"));
        let own = path.parent().unwrap().to_path_buf();
        let children = if path.file_name().is_some_and(|file| file == "mod.rs") {
            own.clone()
        } else {
            path.with_extension("")
        };
        self.items(&child(module, name), (&children, &own), &file.items);
    }

    fn items(&mut self, module: &str, (dir, own): (&Path, &Path), items: &[syn::Item]) {
        self.modules.entry(module.to_owned()).or_default();
        for item in items {
            match item {
                syn::Item::Use(item) if !test_only(&item.attrs) => {
                    let entry = self.modules.entry(module.to_owned()).or_default();
                    uses(&item.tree, &mut Vec::new(), entry);
                }
                syn::Item::Struct(item) if !test_only(&item.attrs) => {
                    self.definitions.insert(
                        full(module, &item.ident.to_string()),
                        Definition {
                            module: module.to_owned(),
                            public: matches!(item.vis, syn::Visibility::Public(_)),
                            fields: fields(&item.fields, ""),
                        },
                    );
                }
                syn::Item::Enum(item) if !test_only(&item.attrs) => {
                    self.definitions.insert(
                        full(module, &item.ident.to_string()),
                        Definition {
                            module: module.to_owned(),
                            public: matches!(item.vis, syn::Visibility::Public(_)),
                            fields: item
                                .variants
                                .iter()
                                .filter(|variant| !test_only(&variant.attrs))
                                .flat_map(|variant| {
                                    fields(&variant.fields, &format!("{}.", variant.ident))
                                })
                                .collect(),
                        },
                    );
                }
                syn::Item::Type(item) if !test_only(&item.attrs) => {
                    self.definitions.insert(
                        full(module, &item.ident.to_string()),
                        Definition {
                            module: module.to_owned(),
                            public: matches!(item.vis, syn::Visibility::Public(_)),
                            fields: vec![("=".to_owned(), type_paths(&item.ty))],
                        },
                    );
                }
                syn::Item::Macro(item) if !test_only(&item.attrs) => {
                    match (&item.ident, item.mac.path.is_ident("macro_rules")) {
                        (Some(name), true) => match expand::rules(item.mac.tokens.clone()) {
                            Some(rules) => self
                                .macros
                                .entry(name.to_string())
                                .or_default()
                                .push((module.to_owned(), std::rc::Rc::new(rules))),
                            None => self
                                .unexpanded
                                .push(format!("{module}: macro_rules! {name} could not be parsed")),
                        },
                        _ => self.pending.push((
                            module.to_owned(),
                            item.mac
                                .path
                                .segments
                                .iter()
                                .map(|segment| segment.ident.to_string())
                                .collect(),
                            item.mac.tokens.clone(),
                        )),
                    }
                }
                syn::Item::Mod(item) if !test_only(&item.attrs) => {
                    let name = item.ident.to_string();
                    match &item.content {
                        Some((_, content)) => {
                            let nested = dir.join(&name);
                            self.items(&child(module, &name), (&nested, &nested), content);
                        }
                        None => self.file(module, (dir, own), &name, &item.attrs),
                    }
                }
                _ => {}
            }
        }
    }

    fn base(&self, module: &str, segments: &[String], depth: usize) -> Option<Vec<String>> {
        let (first, rest) = segments.split_first()?;
        let mut base: Vec<String> = match first.as_str() {
            "crate" => Vec::new(),
            "self" => split(module),
            "super" => {
                let mut parent = split(module);
                parent.pop()?;
                parent
            }
            name => {
                let current = self.modules.get(module)?;
                if let Some(targets) = current.imports.get(name) {
                    let mut resolved = targets
                        .iter()
                        .find_map(|target| self.base(module, target, depth + 1))?;
                    resolved.extend(rest.iter().cloned());
                    return Some(resolved);
                }
                let local = child(module, name);
                if self.modules.contains_key(&local)
                    || self.definitions.contains_key(&format!("crate::{local}"))
                {
                    split(module)
                        .into_iter()
                        .chain(std::iter::once(name.to_owned()))
                        .collect()
                } else {
                    for glob in &current.globs {
                        let mut candidate = glob.clone();
                        candidate.push(name.to_owned());
                        if let Some(resolved) = self.resolve(module, &candidate, depth + 1) {
                            let mut segments = split(&resolved["crate::".len()..]);
                            segments.extend(rest.iter().cloned());
                            return Some(segments);
                        }
                    }
                    return None;
                }
            }
        };
        if !matches!(first.as_str(), "crate" | "self" | "super") {
            base.extend(rest.iter().cloned());
            return Some(base);
        }
        let mut walked = base;
        let mut rest = rest.to_vec();
        while let Some(next) = rest.first().cloned() {
            if next == "super" {
                walked.pop()?;
                rest.remove(0);
            } else {
                break;
            }
        }
        walked.extend(rest);
        Some(walked)
    }

    fn resolve(&self, module: &str, segments: &[String], depth: usize) -> Option<String> {
        let key = (module.to_owned(), segments.to_vec());
        if let Some(known) = self.resolved.borrow().get(&key) {
            return known.clone();
        }
        let resolved = self.resolve_uncached(module, segments, depth);
        if depth == 0 {
            self.resolved.borrow_mut().insert(key, resolved.clone());
        }
        resolved
    }

    fn resolve_uncached(&self, module: &str, segments: &[String], depth: usize) -> Option<String> {
        if depth > 32 {
            return None;
        }
        let absolute = self.base(module, segments, depth)?;
        let path = format!("crate::{}", absolute.join("::"));
        if self.definitions.contains_key(&path) {
            return Some(path);
        }
        let (name, parent) = absolute.split_last()?;
        let parent = parent.join("::");
        let owner = self.modules.get(&parent)?;
        if owner.imports.contains_key(name) || !owner.globs.is_empty() {
            return self.resolve(&parent, std::slice::from_ref(name), depth + 1);
        }
        None
    }

    fn violations(&self, permitted: &[Permitted]) -> Vec<String> {
        let mut queue: VecDeque<(String, String)> = self
            .definitions
            .iter()
            .filter(|(_, definition)| definition.public)
            .map(|(path, _)| (path.clone(), path.clone()))
            .collect();
        let mut seen: BTreeSet<String> = queue.iter().map(|(path, _)| path.clone()).collect();
        let mut found = Vec::new();
        while let Some((path, trail)) = queue.pop_front() {
            let definition = &self.definitions[&path];
            for (field, types) in &definition.fields {
                for ty in types {
                    let Some(target) = self.resolve(&definition.module, ty, 0) else {
                        continue;
                    };
                    if TARGETS.contains(&target.as_str()) {
                        let allowed = permitted
                            .iter()
                            .any(|(owner, slot, _)| *owner == path && slot == field);
                        if !allowed {
                            found.push(format!("{trail} :: {path}.{field}"));
                        }
                    } else if seen.insert(target.clone()) {
                        queue.push_back((target.clone(), format!("{trail} > {path}.{field}")));
                    }
                }
            }
        }
        found
    }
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

const EVIDENCE: (&str, &str) = (
    "wire::product::evidence",
    "pub(crate) struct Evidence;\npub(crate) struct SentCredentials;\n",
);

#[test]
fn public_types_hold_only_detached_redaction_evidence() {
    let krate = Crate::load(&root());
    assert!(krate.unexpanded.is_empty(), "{:#?}", krate.unexpanded);
    let found = krate.violations(PERMITTED);
    assert!(found.is_empty(), "{found:#?}");
    for (owner, field, reason) in PERMITTED {
        assert!(!reason.is_empty());
        let others: Vec<_> = PERMITTED
            .iter()
            .copied()
            .filter(|(other, slot, _)| (other, slot) != (owner, field))
            .collect();
        let needed = krate
            .violations(&others)
            .iter()
            .any(|violation| violation.ends_with(&format!(":: {owner}.{field}")));
        assert!(needed, "{owner}.{field}");
    }
}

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
fn macro_declared_types_are_in_the_inventory() {
    let krate = Crate::load(&root());
    assert!(
        krate
            .definitions
            .keys()
            .any(|path| path.ends_with("::GetCallerIdentityOutput"))
    );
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
        krate.unexpanded,
        ["probe: unknown_declaring! is not a resolvable crate macro"]
    );
}
