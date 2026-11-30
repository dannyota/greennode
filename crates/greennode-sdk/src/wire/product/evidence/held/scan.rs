use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use syn::visit::Visit;

mod expand;
mod macros;
#[cfg(test)]
mod regressions;

const TARGETS: &[&str] = &[
    "crate::wire::product::evidence::Evidence",
    "crate::wire::product::evidence::SentCredentials",
];

type Permitted = (&'static str, &'static str, &'static str);

const FAILURE_RULE: &str = "the evidence scan fails closed: every item macro must resolve to exactly one applicable crate definition by Rust's textual or path-based scoping and expand, and every item it reaches must be of a kind the scan analyses; anything unresolved, ambiguous or unanalysable fails";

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
    rules: Vec<Rules>,
    exports: BTreeMap<(String, String), usize>,
    pending: Vec<Pending>,
    uncertain: Vec<String>,
}

type Scope = std::rc::Rc<Vec<(String, usize)>>;

struct Pending {
    module: String,
    path: Vec<String>,
    tokens: proc_macro2::TokenStream,
    textual: Option<usize>,
    scope: Scope,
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

fn item_attrs(item: &syn::Item) -> Option<&[syn::Attribute]> {
    Some(match item {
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
        _ => return None,
    })
}

fn item_kind(item: &syn::Item) -> &'static str {
    match item {
        syn::Item::ExternCrate(_) => "extern crate",
        syn::Item::ForeignMod(_) => "foreign module",
        syn::Item::TraitAlias(_) => "trait alias",
        syn::Item::Verbatim(_) => "verbatim",
        _ => "unknown",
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

fn fields<'a>(
    fields: impl IntoIterator<Item = &'a syn::Field>,
    prefix: &str,
) -> Vec<(String, Vec<Vec<String>>)> {
    fields
        .into_iter()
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
        krate.items("", (root, root), &file.items, Scope::default());
        krate.expand_macros();
        krate
    }

    fn from_sources(sources: &[(&str, &str)]) -> Self {
        let mut krate = Self::default();
        for (module, source) in sources {
            let file = syn::parse_file(source).unwrap();
            krate.items(
                module,
                (Path::new(""), Path::new("")),
                &file.items,
                Scope::default(),
            );
        }
        krate.expand_macros();
        krate
    }

    fn file(
        &mut self,
        module: &str,
        (dir, own): (&Path, &Path),
        name: &str,
        (attrs, scope): (&[syn::Attribute], Scope),
    ) -> Scope {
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
        self.items(&child(module, name), (&children, &own), &file.items, scope)
    }

    fn items(
        &mut self,
        module: &str,
        (dir, own): (&Path, &Path),
        items: &[syn::Item],
        mut scope: Scope,
    ) -> Scope {
        self.modules.entry(module.to_owned()).or_default();
        for item in items {
            if item_attrs(item).is_some_and(test_only) {
                continue;
            }
            match item {
                syn::Item::Use(item) => {
                    let entry = self.modules.entry(module.to_owned()).or_default();
                    uses(&item.tree, &mut Vec::new(), entry);
                    let mut leaves = Vec::new();
                    macros::use_leaves(&item.tree, &mut Vec::new(), &mut leaves);
                    for (target, alias) in leaves {
                        let original = match target.as_slice() {
                            [name] => name,
                            [first, name] if first == "self" => name,
                            _ => continue,
                        };
                        if let Some((_, id)) =
                            scope.iter().rev().find(|(defined, _)| defined == original)
                        {
                            self.exports.insert((module.to_owned(), alias), *id);
                        }
                    }
                }
                syn::Item::Struct(item) => {
                    self.definitions.insert(
                        full(module, &item.ident.to_string()),
                        Definition {
                            module: module.to_owned(),
                            public: matches!(item.vis, syn::Visibility::Public(_)),
                            fields: fields(&item.fields, ""),
                        },
                    );
                }
                syn::Item::Enum(item) => {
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
                syn::Item::Type(item) => {
                    self.definitions.insert(
                        full(module, &item.ident.to_string()),
                        Definition {
                            module: module.to_owned(),
                            public: matches!(item.vis, syn::Visibility::Public(_)),
                            fields: vec![("=".to_owned(), type_paths(&item.ty))],
                        },
                    );
                }
                syn::Item::Union(item) => {
                    self.definitions.insert(
                        full(module, &item.ident.to_string()),
                        Definition {
                            module: module.to_owned(),
                            public: matches!(item.vis, syn::Visibility::Public(_)),
                            fields: fields(&item.fields.named, ""),
                        },
                    );
                }
                syn::Item::Const(item) => self.value(module, &item.ident, &item.vis, &item.ty),
                syn::Item::Static(item) => self.value(module, &item.ident, &item.vis, &item.ty),
                syn::Item::Macro(item) => {
                    match (&item.ident, item.mac.path.is_ident("macro_rules")) {
                        (Some(name), true) => match expand::rules(item.mac.tokens.clone()) {
                            Some(rules) => {
                                self.rules.push(std::rc::Rc::new(rules));
                                let id = self.rules.len() - 1;
                                let mut extended = scope.as_ref().clone();
                                extended.push((name.to_string(), id));
                                scope = std::rc::Rc::new(extended);
                                if item
                                    .attrs
                                    .iter()
                                    .any(|attr| attr.path().is_ident("macro_export"))
                                {
                                    self.exports.insert((String::new(), name.to_string()), id);
                                }
                            }
                            None => self
                                .uncertain
                                .push(format!("{module}: macro_rules! {name} could not be parsed")),
                        },
                        _ => {
                            let path: Vec<String> = item
                                .mac
                                .path
                                .segments
                                .iter()
                                .map(|segment| segment.ident.to_string())
                                .collect();
                            let textual = match path.as_slice() {
                                [name] => scope
                                    .iter()
                                    .rev()
                                    .find(|(defined, _)| defined == name)
                                    .map(|(_, id)| *id),
                                _ => None,
                            };
                            self.pending.push(Pending {
                                module: module.to_owned(),
                                path,
                                tokens: item.mac.tokens.clone(),
                                textual,
                                scope: scope.clone(),
                            });
                        }
                    }
                }
                syn::Item::Mod(item) => {
                    let name = item.ident.to_string();
                    let inner = match &item.content {
                        Some((_, content)) => {
                            let nested = dir.join(&name);
                            self.items(
                                &child(module, &name),
                                (&nested, &nested),
                                content,
                                scope.clone(),
                            )
                        }
                        None => self.file(module, (dir, own), &name, (&item.attrs, scope.clone())),
                    };
                    if item
                        .attrs
                        .iter()
                        .any(|attr| attr.path().is_ident("macro_use"))
                    {
                        scope = inner;
                    }
                }
                syn::Item::Fn(_) | syn::Item::Impl(_) | syn::Item::Trait(_) => {}
                other => self.uncertain.push(format!(
                    "{module}: an item of kind {} cannot be analysed",
                    item_kind(other)
                )),
            }
        }
        scope
    }

    fn value(&mut self, module: &str, ident: &syn::Ident, vis: &syn::Visibility, ty: &syn::Type) {
        self.definitions.insert(
            full(module, &ident.to_string()),
            Definition {
                module: module.to_owned(),
                public: matches!(vis, syn::Visibility::Public(_)),
                fields: vec![("=".to_owned(), type_paths(ty))],
            },
        );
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
    assert!(
        krate.uncertain.is_empty(),
        "{FAILURE_RULE}: {:#?}",
        krate.uncertain
    );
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
fn macro_declared_types_are_in_the_inventory() {
    let krate = Crate::load(&root());
    assert!(
        krate
            .definitions
            .keys()
            .any(|path| path.ends_with("::GetCallerIdentityOutput"))
    );
}
