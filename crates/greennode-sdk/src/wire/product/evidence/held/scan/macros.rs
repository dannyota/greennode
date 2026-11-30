use std::collections::BTreeSet;
use std::path::Path;

use super::{Crate, NON_DECLARING, Pending, expand};

impl Crate {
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
                && let Some(owner) = self.base(module, prefix, 0)
            {
                self.collect_macros(&owner.join("::"), original, visited, found);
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
            if let Some(owner) = self.base(module, glob, 0) {
                self.collect_macros(&owner.join("::"), name, visited, found);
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
                .base(&pending.module, prefix, 0)
                .map(|owner| self.macros_named(&owner.join("::"), name))
                .unwrap_or_default(),
            [] => BTreeSet::new(),
        };
        match candidates.len() {
            1 => Ok(*candidates.first().unwrap()),
            0 => Err("is not a resolvable crate macro".to_owned()),
            many => Err(format!(
                "is ambiguous between {many} crate macro definitions"
            )),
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
                match expand::expand(&self.rules[id], invocation.tokens)
                    .and_then(|tokens| syn::parse2::<syn::File>(tokens).ok())
                {
                    Some(file) => {
                        self.items(
                            &module,
                            (Path::new(""), Path::new("")),
                            &file.items,
                            invocation.scope,
                        );
                    }
                    None => self
                        .uncertain
                        .push(format!("{module}: {joined}! could not be expanded")),
                }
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
