use std::collections::BTreeSet;

use super::resolve::Target;
use super::shape::{Shape, Walk};
use super::{Crate, TypeDef};

const AUTO_TRAITS: &[&str] = &["Send", "Sync", "Unpin"];

const CLOSURE_TRAITS: &[&str] = &["std::ops::Fn", "std::ops::FnMut", "std::ops::FnOnce"];

pub(super) struct ImplDef {
    pub(super) module: String,
    pub(super) trait_path: Vec<String>,
    pub(super) self_shape: Shape,
    pub(super) params: Vec<(String, Vec<Vec<String>>)>,
}

pub(super) fn path_names(path: &syn::Path) -> Vec<String> {
    let mut names = Vec::new();
    if path.leading_colon.is_some() {
        names.push("::".to_owned());
    }
    names.extend(
        path.segments
            .iter()
            .map(|segment| segment.ident.to_string()),
    );
    names
}

pub(super) fn auto_trait(names: &[String]) -> bool {
    names
        .last()
        .is_some_and(|last| AUTO_TRAITS.contains(&last.as_str()))
}

pub(super) fn impl_params(generics: &syn::Generics) -> Vec<(String, Vec<Vec<String>>)> {
    let mut params: Vec<(String, Vec<Vec<String>>)> = Vec::new();
    let bound_paths =
        |bounds: &syn::punctuated::Punctuated<syn::TypeParamBound, syn::Token![+]>| {
            bounds
                .iter()
                .filter_map(|bound| match bound {
                    syn::TypeParamBound::Trait(bound) => Some(path_names(&bound.path)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
    for param in &generics.params {
        if let syn::GenericParam::Type(param) = param {
            params.push((param.ident.to_string(), bound_paths(&param.bounds)));
        }
    }
    if let Some(clause) = &generics.where_clause {
        for predicate in &clause.predicates {
            if let syn::WherePredicate::Type(predicate) = predicate
                && let syn::Type::Path(bounded) = &predicate.bounded_ty
                && let Some(ident) = bounded.path.get_ident()
                && let Some((_, bounds)) = params.iter_mut().find(|(name, _)| ident == name)
            {
                bounds.extend(bound_paths(&predicate.bounds));
            }
        }
    }
    params
}

impl Crate {
    pub(super) fn check_dyn(
        &self,
        site @ (owner, field, definition, trail): (&str, &str, &TypeDef, &str),
        traits: &[Vec<String>],
        walk: &mut Walk<'_>,
    ) {
        for names in traits {
            match self.resolve_type(&definition.module, names) {
                Ok(Target::Trait(path)) => {
                    self.check_implementors(site, &path, walk, &mut BTreeSet::new());
                }
                Ok(Target::External(path))
                    if super::ERASED_EXTERNAL
                        .iter()
                        .any(|(_, erased)| *erased == path) =>
                {
                    self.check_implementors(site, &path, walk, &mut BTreeSet::new());
                }
                Ok(Target::External(path)) if CLOSURE_TRAITS.contains(&path.as_str()) => {
                    let allowed = walk
                        .allowances
                        .opaque
                        .iter()
                        .any(|(permitted, slot, _)| *permitted == owner && *slot == field);
                    if allowed {
                        walk.used.insert(format!("{owner}.{field}"));
                    } else {
                        walk.found.push(format!(
                            "{trail} :: {owner}.{field} uses a closure trait object"
                        ));
                    }
                }
                Ok(other) => walk.found.push(format!(
                    "{trail} :: {owner}.{field} uses a trait object of {other:?}"
                )),
                Err(reason) => walk
                    .found
                    .push(format!("{trail} :: {owner}.{field} trait object {reason}")),
            }
        }
    }

    fn implementors(&self, trait_path: &str) -> Vec<&super::traits::ImplDef> {
        self.impls
            .iter()
            .filter(|implementation| {
                matches!(
                    self.resolve_type(&implementation.module, &implementation.trait_path),
                    Ok(Target::Trait(path) | Target::External(path)) if path == trait_path
                )
            })
            .collect()
    }

    pub(super) fn check_implementors(
        &self,
        (owner, field, definition, trail): (&str, &str, &TypeDef, &str),
        trait_path: &str,
        walk: &mut Walk<'_>,
        visited: &mut BTreeSet<String>,
    ) {
        if !visited.insert(trait_path.to_owned()) {
            return;
        }
        for implementation in self.implementors(trait_path) {
            let label = format!("{field} as {trait_path}");
            let bounds_of = |name: &str| {
                implementation
                    .params
                    .iter()
                    .find(|(param, _)| param == name)
                    .map(|(_, bounds)| bounds.clone())
            };
            if let Shape::Path(segments) = &implementation.self_shape
                && let [(name, args)] = segments.as_slice()
                && args.is_empty()
                && let Some(bounds) = bounds_of(name)
            {
                self.check_bounds(
                    (owner, &label, definition, trail),
                    (implementation, trait_path),
                    &bounds,
                    walk,
                    visited,
                );
                continue;
            }
            if let Shape::Path(segments) = &implementation.self_shape {
                let names: Vec<String> = segments.iter().map(|(name, _)| name.clone()).collect();
                if let Ok(Target::Type(path)) = self.resolve_type(&implementation.module, &names)
                    && walk
                        .allowances
                        .closure_backed
                        .iter()
                        .any(|(backed, _)| *backed == path)
                {
                    walk.used.insert(path);
                    continue;
                }
            }
            let pseudo = TypeDef {
                module: implementation.module.clone(),
                public: false,
                params: implementation
                    .params
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect(),
                fields: Vec::new(),
            };
            self.check_shape(
                (owner, &label, &pseudo, trail),
                &implementation.self_shape,
                walk,
            );
            for (_, bounds) in &implementation.params {
                self.check_bounds(
                    (owner, &label, definition, trail),
                    (implementation, trait_path),
                    bounds,
                    walk,
                    visited,
                );
            }
        }
    }

    fn check_bounds(
        &self,
        site @ (owner, field, _, trail): (&str, &str, &TypeDef, &str),
        (implementation, trait_path): (&ImplDef, &str),
        bounds: &[Vec<String>],
        walk: &mut Walk<'_>,
        visited: &mut BTreeSet<String>,
    ) {
        let mut constrained = false;
        for bound in bounds {
            if auto_trait(bound) {
                continue;
            }
            match self.resolve_type(&implementation.module, bound) {
                Ok(Target::Trait(path)) => {
                    constrained = true;
                    self.check_implementors(site, &path, walk, visited);
                }
                Ok(_) => {}
                Err(reason) => walk.found.push(format!(
                    "{trail} :: {owner}.{field} has an implementor bound that does not resolve: {reason}"
                )),
            }
        }
        if !constrained
            && walk
                .allowances
                .caller_supplied
                .iter()
                .any(|(supplied, _, _)| *supplied == trait_path)
        {
            walk.used.insert(trait_path.to_owned());
        } else if !constrained {
            walk.found.push(format!(
                "{trail} :: {owner}.{field} has an implementor whose type parameter has no crate trait bound"
            ));
        }
    }

    pub(super) fn implements(&self, trait_path: &str, target: &str) -> bool {
        self.implementors(trait_path).iter().any(|implementation| {
            let Shape::Path(segments) = &implementation.self_shape else {
                return false;
            };
            let names: Vec<String> = segments.iter().map(|(name, _)| name.clone()).collect();
            matches!(self.resolve_type(&implementation.module, &names), Ok(Target::Type(path)) if path == target)
        })
    }
}
