use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

use super::{Crate, NON_DECLARING, Pending, Scope, expand};

impl Crate {
    pub(super) fn item_macro(
        &mut self,
        module: &str,
        item: &syn::ItemMacro,
        scope: Scope,
    ) -> Scope {
        let path: Vec<String> = item
            .mac
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        if let (Some(name), [macro_rules]) = (&item.ident, path.as_slice())
            && macro_rules == "macro_rules"
        {
            if self.overrides.is_some() {
                self.uncertain.push(format!(
                    "{module}: macro_rules! {name} produced by an expansion is not supported"
                ));
                return scope;
            }
            return match expand::rules(item.mac.tokens.clone()) {
                Ok(rules) => {
                    self.rules.push(std::rc::Rc::new(rules));
                    self.macro_sources
                        .push((name.to_string(), item.mac.tokens.clone()));
                    let id = self.rules.len() - 1;
                    if item
                        .attrs
                        .iter()
                        .any(|attr| attr.path().is_ident("macro_export"))
                    {
                        self.exports.insert((String::new(), name.to_string()), id);
                    }
                    let mut extended = scope.as_ref().clone();
                    extended.push((name.to_string(), id));
                    std::rc::Rc::new(extended)
                }
                Err(reason) => {
                    self.uncertain
                        .push(format!("{module}: macro_rules! {name}: {reason}"));
                    scope
                }
            };
        }
        let tokens = match self.overrides.as_mut() {
            Some(queue) => match queue.pop_front() {
                Some(tokens) => tokens,
                None => {
                    self.uncertain.push(format!(
                        "{module}: {}! inside an expansion could not be located",
                        path.join("::")
                    ));
                    return scope;
                }
            },
            None => item.mac.tokens.clone(),
        };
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
            tokens,
            textual,
            scope: scope.clone(),
        });
        scope
    }

    fn macros_named(&self, module: &str, name: &str) -> BTreeSet<usize> {
        let mut found = BTreeSet::new();
        self.collect_macros(module, name, &mut BTreeSet::new(), &mut found);
        found
    }

    fn collect_macros(
        &self,
        module: &str,
        name: &str,
        visited: &mut BTreeSet<(String, String)>,
        found: &mut BTreeSet<usize>,
    ) {
        if !visited.insert((module.to_owned(), name.to_owned())) {
            return;
        }
        if let Some(id) = self.exports.get(&(module.to_owned(), name.to_owned())) {
            found.insert(*id);
        }
        let Some(current) = self.modules.get(module) else {
            return;
        };
        for target in current.imports.get(name).into_iter().flatten() {
            if let [prefix @ .., original] = target.as_slice()
                && !prefix.is_empty()
                && let Some(owner) = self.module_of(module, prefix)
            {
                self.collect_macros(&owner, original, visited, found);
            }
        }
        let explicit = current.imports.contains_key(name)
            || self
                .exports
                .contains_key(&(module.to_owned(), name.to_owned()));
        if explicit {
            return;
        }
        for glob in &current.globs {
            if let Some(owner) = self.module_of(module, glob) {
                self.collect_macros(&owner, name, visited, found);
            }
        }
    }

    fn macro_for(&self, pending: &Pending) -> Result<usize, String> {
        if let Some(id) = pending.textual {
            return Ok(id);
        }
        let candidates = match pending.path.as_slice() {
            [name] => self.macros_named(&pending.module, name),
            [prefix @ .., name] => self
                .module_of(&pending.module, prefix)
                .map(|owner| self.macros_named(&owner, name))
                .unwrap_or_default(),
            [] => BTreeSet::new(),
        };
        let mut candidates = candidates.into_iter();
        match (candidates.next(), candidates.next()) {
            (Some(id), None) => Ok(id),
            (None, _) => Err("is not a resolvable crate macro".to_owned()),
            (Some(_), Some(_)) => Err("is ambiguous between crate macro definitions".to_owned()),
        }
    }

    pub(super) fn expand_macros(&mut self) {
        for _ in 0..16 {
            let pending = std::mem::take(&mut self.pending);
            if pending.is_empty() {
                return;
            }
            for invocation in pending {
                let joined = invocation.path.join("::");
                let module = invocation.module.clone();
                let id = match self.macro_for(&invocation) {
                    Ok(id) => id,
                    Err(_) if NON_DECLARING.iter().any(|(name, _)| *name == joined) => continue,
                    Err(reason) => {
                        self.uncertain.push(format!("{module}: {joined}! {reason}"));
                        continue;
                    }
                };
                let expanded = match expand::expand(&self.rules[id], invocation.tokens) {
                    Ok(expanded) => expanded,
                    Err(reason) => {
                        self.uncertain.push(format!("{module}: {joined}! {reason}"));
                        continue;
                    }
                };
                let invocations: VecDeque<_> = expand::top_level_invocations(&expanded)
                    .into_iter()
                    .collect();
                let Ok(file) = syn::parse2::<syn::File>(expand::strip(expanded)) else {
                    self.uncertain
                        .push(format!("{module}: {joined}! expands to unparsable items"));
                    continue;
                };
                if file
                    .items
                    .iter()
                    .any(|item| matches!(item, syn::Item::Mod(_)))
                {
                    self.uncertain.push(format!(
                        "{module}: {joined}! expands to a module, which is not supported"
                    ));
                    continue;
                }
                let expected = file
                    .items
                    .iter()
                    .filter(|item| matches!(item, syn::Item::Macro(item) if item.ident.is_none()))
                    .count();
                if expected != invocations.len() {
                    self.uncertain.push(format!(
                        "{module}: {joined}! expands to macro invocations that could not be located"
                    ));
                    continue;
                }
                self.overrides = Some(invocations);
                self.items(
                    &module,
                    (Path::new(""), Path::new("")),
                    &file.items,
                    invocation.scope,
                );
                self.overrides = None;
            }
        }
        for invocation in std::mem::take(&mut self.pending) {
            self.uncertain.push(format!(
                "{}: {}! nests too deeply",
                invocation.module,
                invocation.path.join("::")
            ));
        }
    }
}

pub(super) fn use_leaves(
    tree: &syn::UseTree,
    prefix: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, String)>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            use_leaves(&path.tree, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            let mut target = prefix.clone();
            target.push(name.ident.to_string());
            out.push((target, name.ident.to_string()));
        }
        syn::UseTree::Rename(rename) => {
            let mut target = prefix.clone();
            target.push(rename.ident.to_string());
            out.push((target, rename.rename.to_string()));
        }
        syn::UseTree::Glob(_) => {}
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                use_leaves(tree, prefix, out);
            }
        }
    }
}
