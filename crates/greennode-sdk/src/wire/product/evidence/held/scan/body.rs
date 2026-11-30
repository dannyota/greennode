use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::Visit;

use super::cfg::active;
use super::resolve::Target;
use super::traits::path_names;
use super::{Crate, Scope, child, item_attrs};

pub(super) enum Body<'a> {
    Block(&'a syn::Block),
    Expr(&'a syn::Expr),
    Macro(&'a syn::Macro),
}

pub(super) struct Owner {
    pub(super) path: Option<Vec<String>>,
    pub(super) inherent: bool,
}

pub(super) struct BodyRecord {
    module: String,
    self_path: Option<Vec<String>>,
    inherent: bool,
    paths: Vec<Vec<String>>,
    macros: BTreeSet<String>,
}

struct BodyScan<'ast> {
    items: Vec<&'ast syn::Item>,
    paths: Vec<Vec<String>>,
    macros: BTreeSet<String>,
    active: &'ast dyn Fn(&[syn::Attribute]) -> bool,
}

impl<'ast> Visit<'ast> for BodyScan<'ast> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if (self.active)(item_attrs(item)) {
            self.items.push(item);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if (self.active)(&local.attrs) {
            syn::visit::visit_local(self, local);
        }
    }

    fn visit_expr_block(&mut self, block: &'ast syn::ExprBlock) {
        if (self.active)(&block.attrs) {
            syn::visit::visit_expr_block(self, block);
        }
    }

    fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
        if (self.active)(&expr.attrs) {
            syn::visit::visit_expr_struct(self, expr);
        }
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        if (self.active)(&expr.attrs) {
            syn::visit::visit_expr_path(self, expr);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        self.paths.push(path_names(path));
        syn::visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if let Some(last) = mac.path.segments.last() {
            self.macros.insert(last.ident.to_string());
        }
        token_paths(mac.tokens.clone(), &mut self.paths, &mut self.macros);
    }
}

#[derive(Default)]
pub(super) struct ItemFinder(bool);

impl<'ast> Visit<'ast> for ItemFinder {
    fn visit_item(&mut self, _: &'ast syn::Item) {
        self.0 = true;
    }
}

pub(super) fn token_paths(
    stream: TokenStream,
    paths: &mut Vec<Vec<String>>,
    macros: &mut BTreeSet<String>,
) {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let mut current: Vec<String> = Vec::new();
    let mut joined = false;
    let flush = |current: &mut Vec<String>, paths: &mut Vec<Vec<String>>| {
        if current.iter().any(|segment| segment != "::") {
            paths.push(std::mem::take(current));
        }
        current.clear();
    };
    let mut at = 0;
    while at < tokens.len() {
        let punct = |offset: usize, expected: char| matches!(tokens.get(at + offset), Some(TokenTree::Punct(punct)) if punct.as_char() == expected);
        match &tokens[at] {
            TokenTree::Ident(ident) => {
                if !joined {
                    flush(&mut current, paths);
                }
                current.push(ident.to_string());
                joined = false;
                if punct(1, '!') && !punct(2, '=') {
                    macros.insert(ident.to_string());
                }
            }
            TokenTree::Punct(punct_token) if punct_token.as_char() == '$' => {
                flush(&mut current, paths);
                joined = false;
                if let Some(TokenTree::Ident(ident)) = tokens.get(at + 1) {
                    if ident == "crate" {
                        current.push("crate".to_owned());
                    }
                    at += 1;
                }
            }
            TokenTree::Punct(_) if punct(0, ':') && punct(1, ':') => {
                if current.is_empty() {
                    current.push("::".to_owned());
                }
                joined = true;
                at += 1;
            }
            TokenTree::Group(group) => {
                flush(&mut current, paths);
                joined = false;
                token_paths(group.stream(), paths, macros);
            }
            _ => {
                flush(&mut current, paths);
                joined = false;
            }
        }
        at += 1;
    }
    flush(&mut current, paths);
}

impl Crate {
    pub(super) fn body(
        &mut self,
        module: &str,
        name: &str,
        (body, owner): (Body<'_>, Option<&Owner>),
        scope: Scope,
    ) {
        let config = self.config;
        let check = move |attrs: &[syn::Attribute]| active(attrs, config).unwrap_or(true);
        let mut scan = BodyScan {
            items: Vec::new(),
            paths: Vec::new(),
            macros: BTreeSet::new(),
            active: &check,
        };
        match body {
            Body::Block(block) => scan.visit_block(block),
            Body::Expr(expr) => scan.visit_expr(expr),
            Body::Macro(mac) => scan.visit_macro(mac),
        }
        let context = if scan.items.is_empty() {
            module.to_owned()
        } else {
            let base = child(module, name);
            let count = self.locals.entry(base.clone()).or_insert(0);
            *count += 1;
            let local = if *count == 1 {
                base
            } else {
                format!("{base}#{count}")
            };
            self.modules
                .entry(local.clone())
                .or_default()
                .globs
                .push(vec!["super".to_owned()]);
            let items = scan.items.clone();
            self.items(&local, (Path::new(""), Path::new("")), items, scope);
            local
        };
        self.bodies.push(BodyRecord {
            module: context,
            self_path: owner.and_then(|owner| owner.path.clone()),
            inherent: owner.is_some_and(|owner| owner.inherent),
            paths: scan.paths,
            macros: scan.macros,
        });
    }

    fn member_active(&mut self, module: &str, attrs: &[syn::Attribute]) -> bool {
        match active(attrs, self.config) {
            Ok(active) => active,
            Err(reason) => {
                self.uncertain.push(format!("{module}: {reason}"));
                false
            }
        }
    }

    pub(super) fn impl_item(
        &mut self,
        module: &str,
        item: &syn::ImplItem,
        owner: &Owner,
        scope: Scope,
    ) {
        use syn::visit::{visit_signature, visit_type};
        match item {
            syn::ImplItem::Fn(function) if self.member_active(module, &function.attrs) => {
                self.no_nested_items(module, |finder| visit_signature(finder, &function.sig));
                let name = function.sig.ident.to_string();
                self.body(
                    module,
                    &name,
                    (Body::Block(&function.block), Some(owner)),
                    scope,
                );
            }
            syn::ImplItem::Const(constant) if self.member_active(module, &constant.attrs) => {
                self.no_nested_items(module, |finder| visit_type(finder, &constant.ty));
                let name = constant.ident.to_string();
                self.body(
                    module,
                    &name,
                    (Body::Expr(&constant.expr), Some(owner)),
                    scope,
                );
            }
            syn::ImplItem::Type(alias) if self.member_active(module, &alias.attrs) => {
                self.no_nested_items(module, |finder| visit_type(finder, &alias.ty));
            }
            syn::ImplItem::Macro(mac) if self.member_active(module, &mac.attrs) => {
                self.body(module, "macro", (Body::Macro(&mac.mac), Some(owner)), scope);
            }
            syn::ImplItem::Fn(_)
            | syn::ImplItem::Const(_)
            | syn::ImplItem::Type(_)
            | syn::ImplItem::Macro(_) => {}
            _ => self.uncertain.push(format!(
                "{module}: an impl item of this kind cannot be analysed"
            )),
        }
    }

    pub(super) fn trait_item(&mut self, module: &str, item: &syn::TraitItem, scope: Scope) {
        use syn::visit::{visit_signature, visit_trait_item_type, visit_type};
        match item {
            syn::TraitItem::Fn(function) if self.member_active(module, &function.attrs) => {
                self.no_nested_items(module, |finder| visit_signature(finder, &function.sig));
                if let Some(block) = &function.default {
                    let name = function.sig.ident.to_string();
                    self.body(module, &name, (Body::Block(block), None), scope);
                }
            }
            syn::TraitItem::Const(constant) if self.member_active(module, &constant.attrs) => {
                self.no_nested_items(module, |finder| visit_type(finder, &constant.ty));
                if let Some((_, expr)) = &constant.default {
                    let name = constant.ident.to_string();
                    self.body(module, &name, (Body::Expr(expr), None), scope);
                }
            }
            syn::TraitItem::Type(alias) if self.member_active(module, &alias.attrs) => {
                self.no_nested_items(module, |finder| visit_trait_item_type(finder, alias));
            }
            syn::TraitItem::Macro(mac) if self.member_active(module, &mac.attrs) => {
                self.body(module, "macro", (Body::Macro(&mac.mac), None), scope);
            }
            syn::TraitItem::Fn(_)
            | syn::TraitItem::Const(_)
            | syn::TraitItem::Type(_)
            | syn::TraitItem::Macro(_) => {}
            _ => self.uncertain.push(format!(
                "{module}: a trait item of this kind cannot be analysed"
            )),
        }
    }

    pub(super) fn no_nested_items(&mut self, module: &str, visit: impl FnOnce(&mut ItemFinder)) {
        let mut finder = ItemFinder::default();
        visit(&mut finder);
        if finder.0 {
            self.uncertain.push(format!(
                "{module}: an item nested in a type or signature expression cannot be analysed"
            ));
        }
    }

    pub(super) fn closure_constructions(&self, closure_backed: &[(&str, &str)]) -> Vec<String> {
        let mut found = Vec::new();
        let mut cache: BTreeMap<(&str, Vec<String>), Option<String>> = BTreeMap::new();
        for record in &self.bodies {
            let mut paths = record.paths.clone();
            let mut queue: Vec<String> = record.macros.iter().cloned().collect();
            let mut seen = BTreeSet::new();
            while let Some(name) = queue.pop() {
                if !seen.insert(name.clone()) {
                    continue;
                }
                for (defined, tokens) in &self.macro_sources {
                    if *defined == name {
                        let mut inner = BTreeSet::new();
                        token_paths(tokens.clone(), &mut paths, &mut inner);
                        queue.extend(inner);
                    }
                }
            }
            for path in paths {
                let path = match path.split_first() {
                    Some((first, rest)) if first == "Self" => {
                        let Some(self_path) = &record.self_path else {
                            continue;
                        };
                        if record.inherent {
                            continue;
                        }
                        self_path.iter().chain(rest).cloned().collect()
                    }
                    _ => path,
                };
                for end in 1..=path.len() {
                    let key = (record.module.as_str(), path[..end].to_vec());
                    let resolved = cache.entry(key).or_insert_with(|| {
                        match self.resolve_type(&record.module, &path[..end]) {
                            Ok(Target::Type(resolved)) => Some(resolved),
                            _ => None,
                        }
                    });
                    if let Some(resolved) = resolved
                        && closure_backed.iter().any(|(backed, _)| backed == resolved)
                    {
                        found.push(format!(
                            "{}: production code constructs {resolved}",
                            record.module
                        ));
                        break;
                    }
                }
            }
        }
        found
    }
}
