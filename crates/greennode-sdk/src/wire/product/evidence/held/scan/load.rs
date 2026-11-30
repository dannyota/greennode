use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::cfg::active;
use super::{
    Config, Crate, Module, Scope, TypeDef, child, configs, full, item_attrs, macros, shape, split,
};

impl Crate {
    pub(super) fn new(config: Config) -> Self {
        Self {
            config,
            modules: BTreeMap::new(),
            types: BTreeMap::new(),
            values: Vec::new(),
            rules: Vec::new(),
            exports: BTreeMap::new(),
            pending: Vec::new(),
            overrides: None,
            uncertain: Vec::new(),
            traits: std::collections::BTreeSet::new(),
            impls: Vec::new(),
            bodies: Vec::new(),
            locals: BTreeMap::new(),
        }
    }

    pub(super) fn load(root: &Path, config: Config) -> Self {
        let mut krate = Self::new(config);
        let source = std::fs::read_to_string(root.join("lib.rs")).unwrap();
        let file = syn::parse_file(&source).unwrap();
        krate.items("", (root, root), &file.items, Scope::default());
        krate.expand_macros();
        krate
    }

    pub(super) fn from_sources(sources: &[(&str, &str)]) -> Self {
        let mut krate = Self::new(configs()[0]);
        for (module, _) in sources {
            let segments = split(module);
            for depth in 0..segments.len() {
                krate
                    .modules
                    .entry(segments[..depth].join("::"))
                    .or_default();
            }
        }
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

    pub(super) fn define(&mut self, path: String, definition: TypeDef) {
        if self.types.contains_key(&path) {
            self.uncertain.push(format!(
                "{path} is defined more than once in the type namespace"
            ));
        }
        self.types.insert(path, definition);
    }

    pub(super) fn file(
        &mut self,
        module: &str,
        (dir, own): (&Path, &Path),
        name: &str,
        (attrs, scope): (&[syn::Attribute], Scope),
    ) -> Scope {
        let mut explicit = None;
        for attr in attrs {
            if let syn::Meta::NameValue(value) = &attr.meta
                && value.path.is_ident("path")
            {
                match &value.value {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(path),
                        ..
                    }) => explicit = Some(own.join(path.value())),
                    _ => self.uncertain.push(format!(
                        "{module}::{name} has an unsupported path attribute"
                    )),
                }
            }
        }
        let path: PathBuf = explicit.unwrap_or_else(|| {
            let flat = dir.join(format!("{name}.rs"));
            if flat.exists() {
                flat
            } else {
                dir.join(name).join("mod.rs")
            }
        });
        let Ok(source) = std::fs::read_to_string(&path) else {
            self.uncertain
                .push(format!("{module}::{name} has no readable file at {path:?}"));
            return scope;
        };
        let Ok(file) = syn::parse_file(&source) else {
            self.uncertain
                .push(format!("{module}::{name} could not be parsed"));
            return scope;
        };
        let own = path.parent().unwrap_or(Path::new("")).to_path_buf();
        let children = if path.file_name().is_some_and(|file| file == "mod.rs") {
            own.clone()
        } else {
            path.with_extension("")
        };
        self.items(&child(module, name), (&children, &own), &file.items, scope)
    }

    pub(super) fn items<'a>(
        &mut self,
        module: &str,
        (dir, own): (&Path, &Path),
        items: impl IntoIterator<Item = &'a syn::Item>,
        mut scope: Scope,
    ) -> Scope {
        self.modules.entry(module.to_owned()).or_default();
        for item in items {
            match active(item_attrs(item), self.config) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(reason) => {
                    self.uncertain.push(format!("{module}: {reason}"));
                    continue;
                }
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
                    let mut definition = self.definition(module, &item.vis, &item.generics);
                    let fields = self.fields(module, &item.fields, "");
                    definition.fields.extend(fields);
                    self.define(full(module, &item.ident.to_string()), definition);
                }
                syn::Item::Union(item) => {
                    let mut definition = self.definition(module, &item.vis, &item.generics);
                    let fields = self.fields(module, &item.fields.named, "");
                    definition.fields.extend(fields);
                    self.define(full(module, &item.ident.to_string()), definition);
                }
                syn::Item::Enum(item) => {
                    let mut definition = self.definition(module, &item.vis, &item.generics);
                    for variant in &item.variants {
                        match active(&variant.attrs, self.config) {
                            Ok(true) => {
                                let prefix = format!("{}.", variant.ident);
                                definition.fields.extend(self.fields(
                                    module,
                                    &variant.fields,
                                    &prefix,
                                ));
                            }
                            Ok(false) => {}
                            Err(reason) => self.uncertain.push(format!("{module}: {reason}")),
                        }
                    }
                    self.define(full(module, &item.ident.to_string()), definition);
                }
                syn::Item::Type(item) => {
                    let mut definition = self.definition(module, &item.vis, &item.generics);
                    definition
                        .fields
                        .push(("=".to_owned(), shape::lower(&item.ty)));
                    self.define(full(module, &item.ident.to_string()), definition);
                }
                syn::Item::Const(item) => {
                    self.value(module, &item.ident, &item.vis, &item.ty);
                }
                syn::Item::Static(item) => {
                    self.value(module, &item.ident, &item.vis, &item.ty);
                }
                syn::Item::Macro(item) => scope = self.item_macro(module, item, scope),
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
                syn::Item::Fn(item) => {
                    self.body(module, &item.sig.ident, &item.block, scope.clone());
                }
                syn::Item::Impl(item) => {
                    if let Some((path, _)) = &item.trait_ {
                        self.impls.push(super::traits::ImplDef {
                            module: module.to_owned(),
                            trait_path: super::traits::path_names(path),
                            self_shape: shape::lower(&item.self_ty),
                            params: super::traits::impl_params(&item.generics),
                        });
                    }
                    for impl_item in &item.items {
                        if let syn::ImplItem::Fn(function) = impl_item
                            && active(&function.attrs, self.config).unwrap_or(true)
                        {
                            self.body(module, &function.sig.ident, &function.block, scope.clone());
                        }
                    }
                }
                syn::Item::Trait(item) => {
                    self.traits.insert(full(module, &item.ident.to_string()));
                    for trait_item in &item.items {
                        if let syn::TraitItem::Fn(function) = trait_item
                            && let Some(block) = &function.default
                            && active(&function.attrs, self.config).unwrap_or(true)
                        {
                            self.body(module, &function.sig.ident, block, scope.clone());
                        }
                    }
                }
                _ => self
                    .uncertain
                    .push(format!("{module}: an item of this kind cannot be analysed")),
            }
        }
        scope
    }

    fn body(&mut self, module: &str, name: &syn::Ident, block: &syn::Block, scope: Scope) {
        use syn::visit::Visit;
        let config = self.config;
        let check = move |attrs: &[syn::Attribute]| active(attrs, config).unwrap_or(true);
        let mut scan = super::traits::BodyScan {
            items: Vec::new(),
            paths: Vec::new(),
            names: std::collections::BTreeSet::new(),
            active: &check,
        };
        scan.visit_block(block);
        let context = if scan.items.is_empty() {
            module.to_owned()
        } else {
            let base = child(module, &name.to_string());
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
        self.bodies.push((context, scan.paths, scan.names));
    }

    pub(super) fn definition(
        &mut self,
        module: &str,
        vis: &syn::Visibility,
        generics: &syn::Generics,
    ) -> TypeDef {
        let mut params = Vec::new();
        let mut defaults = Vec::new();
        for param in &generics.params {
            match param {
                syn::GenericParam::Type(param) => {
                    if let Some((_, default)) = &param.default {
                        defaults
                            .push((format!("<{} default>", param.ident), shape::lower(default)));
                    }
                    params.push(param.ident.to_string());
                }
                syn::GenericParam::Const(param) => params.push(param.ident.to_string()),
                syn::GenericParam::Lifetime(_) => {}
            }
        }
        TypeDef {
            module: module.to_owned(),
            public: matches!(vis, syn::Visibility::Public(_)),
            params,
            fields: defaults,
        }
    }

    pub(super) fn fields<'a>(
        &mut self,
        module: &str,
        fields: impl IntoIterator<Item = &'a syn::Field>,
        prefix: &str,
    ) -> Vec<(String, shape::Shape)> {
        let mut out = Vec::new();
        for (index, field) in fields.into_iter().enumerate() {
            match active(&field.attrs, self.config) {
                Ok(true) => {
                    let name = field
                        .ident
                        .as_ref()
                        .map_or_else(|| index.to_string(), ToString::to_string);
                    out.push((format!("{prefix}{name}"), shape::lower(&field.ty)));
                }
                Ok(false) => {}
                Err(reason) => self.uncertain.push(format!("{module}: {reason}")),
            }
        }
        out
    }

    pub(super) fn value(
        &mut self,
        module: &str,
        ident: &syn::Ident,
        vis: &syn::Visibility,
        ty: &syn::Type,
    ) {
        self.values.push((
            full(module, &ident.to_string()),
            TypeDef {
                module: module.to_owned(),
                public: matches!(vis, syn::Visibility::Public(_)),
                params: Vec::new(),
                fields: vec![("=".to_owned(), shape::lower(ty))],
            },
        ));
    }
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
            if ident == "self" {
                if let Some(last) = prefix.last() {
                    module
                        .imports
                        .entry(last.clone())
                        .or_default()
                        .push(prefix.clone());
                }
            } else {
                let mut target = prefix.clone();
                target.push(ident.clone());
                module.imports.entry(ident).or_default().push(target);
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
