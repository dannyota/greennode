use std::collections::{BTreeSet, VecDeque};

use super::resolve::Target;
use super::{Crate, ERASED_EXTERNAL, Permitted, SAFE_EXTERNAL, TARGETS, TypeDef};

pub(super) enum Shape {
    Path(Vec<(String, Vec<Shape>)>),
    Inner(Vec<Shape>),
    Dyn(Vec<Vec<String>>),
    Safe,
    Opaque(&'static str),
}

pub(super) fn lower(ty: &syn::Type) -> Shape {
    match ty {
        syn::Type::Path(path) if path.qself.is_none() => {
            let mut segments = Vec::new();
            if path.path.leading_colon.is_some() {
                segments.push(("::".to_owned(), Vec::new()));
            }
            for segment in &path.path.segments {
                let mut args = Vec::new();
                match &segment.arguments {
                    syn::PathArguments::None => {}
                    syn::PathArguments::AngleBracketed(angle) => {
                        for arg in &angle.args {
                            match arg {
                                syn::GenericArgument::Type(ty) => args.push(lower(ty)),
                                syn::GenericArgument::Lifetime(_)
                                | syn::GenericArgument::Const(_) => {}
                                _ => {
                                    return Shape::Opaque(
                                        "an associated-type or constraint generic argument",
                                    );
                                }
                            }
                        }
                    }
                    syn::PathArguments::Parenthesized(_) => {
                        return Shape::Opaque("a parenthesized path argument");
                    }
                }
                segments.push((segment.ident.to_string(), args));
            }
            Shape::Path(segments)
        }
        syn::Type::Path(_) => Shape::Opaque("a qualified projection type"),
        syn::Type::Reference(reference) => Shape::Inner(vec![lower(&reference.elem)]),
        syn::Type::Ptr(pointer) => Shape::Inner(vec![lower(&pointer.elem)]),
        syn::Type::Slice(slice) => Shape::Inner(vec![lower(&slice.elem)]),
        syn::Type::Array(array) => Shape::Inner(vec![lower(&array.elem)]),
        syn::Type::Paren(paren) => lower(&paren.elem),
        syn::Type::Group(group) => lower(&group.elem),
        syn::Type::Tuple(tuple) => Shape::Inner(tuple.elems.iter().map(lower).collect()),
        syn::Type::FnPtr(_) | syn::Type::Never(_) => Shape::Safe,
        syn::Type::TraitObject(object) => {
            let mut traits = Vec::new();
            for bound in &object.bounds {
                match bound {
                    syn::TypeParamBound::Trait(bound) => {
                        let names = super::traits::path_names(&bound.path);
                        if !super::traits::auto_trait(&names) {
                            traits.push(names);
                        }
                    }
                    syn::TypeParamBound::Lifetime(_) => {}
                    _ => return Shape::Opaque("an unsupported trait-object bound"),
                }
            }
            if traits.is_empty() {
                Shape::Opaque("a trait object with only auto traits")
            } else {
                Shape::Dyn(traits)
            }
        }
        syn::Type::ImplTrait(_) => Shape::Opaque("an impl trait type"),
        syn::Type::Macro(_) => Shape::Opaque("a type macro"),
        syn::Type::Infer(_) => Shape::Opaque("an inferred type"),
        _ => Shape::Opaque("an unsupported type"),
    }
}

pub(super) struct Allowances<'a> {
    pub(super) permitted: &'a [Permitted],
    pub(super) opaque: &'a [Permitted],
    pub(super) closure_backed: &'a [(&'a str, &'a str)],
    pub(super) caller_supplied: &'a [(&'a str, &'a str, &'a str)],
}

pub(super) struct Walk<'a> {
    pub(super) allowances: &'a Allowances<'a>,
    queue: VecDeque<(String, String)>,
    seen: BTreeSet<String>,
    pub(super) found: Vec<String>,
    pub(super) used: BTreeSet<String>,
}

impl Crate {
    pub(super) fn violations(&self, permitted: &[Permitted]) -> Vec<String> {
        self.violations_with(&Allowances {
            permitted,
            opaque: super::OPAQUE_PERMITTED,
            closure_backed: super::CLOSURE_BACKED,
            caller_supplied: super::CALLER_SUPPLIED,
        })
        .0
    }

    pub(super) fn violations_with(
        &self,
        allowances: &Allowances<'_>,
    ) -> (Vec<String>, BTreeSet<String>) {
        let mut walk = Walk {
            allowances,
            queue: VecDeque::new(),
            seen: BTreeSet::new(),
            found: Vec::new(),
            used: BTreeSet::new(),
        };
        for (path, definition) in &self.types {
            if definition.public {
                walk.seen.insert(path.clone());
                walk.queue.push_back((path.clone(), path.clone()));
            }
        }
        for (path, definition) in &self.values {
            if definition.public {
                self.check_fields(path, definition, path, &mut walk);
            }
        }
        while let Some((path, trail)) = walk.queue.pop_front() {
            if let Some(definition) = self.types.get(&path) {
                self.check_fields(&path, definition, &trail, &mut walk);
            }
        }
        (walk.found, walk.used)
    }

    fn check_fields(&self, owner: &str, definition: &TypeDef, trail: &str, walk: &mut Walk<'_>) {
        for (field, shape) in &definition.fields {
            self.check_shape((owner, field, definition, trail), shape, walk);
        }
    }

    pub(super) fn check_shape(
        &self,
        site @ (owner, field, definition, trail): (&str, &str, &TypeDef, &str),
        shape: &Shape,
        walk: &mut Walk<'_>,
    ) {
        match shape {
            Shape::Safe => {}
            Shape::Opaque(reason) => walk
                .found
                .push(format!("{trail} :: {owner}.{field} uses {reason}")),
            Shape::Inner(inner) => {
                for shape in inner {
                    self.check_shape(site, shape, walk);
                }
            }
            Shape::Dyn(traits) => self.check_dyn(site, traits, walk),
            Shape::Path(segments) => {
                for (_, args) in segments {
                    for arg in args {
                        self.check_shape(site, arg, walk);
                    }
                }
                let names: Vec<String> = segments.iter().map(|(name, _)| name.clone()).collect();
                if let [single] = names.as_slice() {
                    if definition.params.contains(single) {
                        return;
                    }
                    if single == "Self" {
                        walk.found
                            .push(format!("{trail} :: {owner}.{field} uses a Self type"));
                        return;
                    }
                }
                if let [single] = names.as_slice()
                    && segments.iter().all(|(_, args)| args.is_empty())
                    && self.resolve_type(&definition.module, &names).is_err()
                    && self.const_visible(&definition.module, single)
                {
                    return;
                }
                match self.resolve_type(&definition.module, &names) {
                    Ok(Target::Type(path)) => {
                        if TARGETS.contains(&path.as_str()) {
                            let allowed = walk
                                .allowances
                                .permitted
                                .iter()
                                .any(|(permitted, slot, _)| *permitted == owner && *slot == field);
                            if !allowed {
                                walk.found.push(format!("{trail} :: {owner}.{field}"));
                            }
                        } else if walk.seen.insert(path.clone()) {
                            walk.queue
                                .push_back((path.clone(), format!("{trail} > {owner}.{field}")));
                        }
                    }
                    Ok(Target::External(path)) => {
                        if !SAFE_EXTERNAL.iter().any(|(safe, _)| *safe == path) {
                            walk.found.push(format!(
                                "{trail} :: {owner}.{field} uses {path}, which is not in SAFE_EXTERNAL"
                            ));
                        }
                        if let Some((_, erased)) = ERASED_EXTERNAL
                            .iter()
                            .find(|(external, _)| *external == path)
                        {
                            self.check_implementors(site, erased, walk, &mut BTreeSet::new());
                        }
                    }
                    Ok(Target::Primitive) => {}
                    Ok(Target::Module(path)) => walk.found.push(format!(
                        "{trail} :: {owner}.{field} names the module {path} as a type"
                    )),
                    Ok(Target::Trait(path)) => walk.found.push(format!(
                        "{trail} :: {owner}.{field} names the trait {path} as a type"
                    )),
                    Err(reason) => walk
                        .found
                        .push(format!("{trail} :: {owner}.{field} {reason}")),
                }
            }
        }
    }
}
