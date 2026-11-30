use std::collections::BTreeSet;

use super::{Crate, child, full};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Target {
    Module(String),
    Type(String),
    External(String),
    Primitive,
    Trait(String),
}

const PRIMITIVES: &[&str] = &[
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64",
    "i128", "isize", "f32", "f64",
];

const PRELUDE: &[(&str, &str)] = &[
    ("Option", "std::option::Option"),
    ("Result", "std::result::Result"),
    ("Vec", "std::vec::Vec"),
    ("String", "std::string::String"),
    ("Box", "std::boxed::Box"),
    ("Fn", "std::ops::Fn"),
    ("FnMut", "std::ops::FnMut"),
    ("FnOnce", "std::ops::FnOnce"),
];

type Visited = BTreeSet<(String, String)>;

impl Crate {
    pub(super) fn resolve_type(&self, module: &str, segments: &[String]) -> Result<Target, String> {
        let found = self.resolve_path(module, segments, &mut Visited::new());
        let mut found = found.into_iter();
        match (found.next(), found.next()) {
            (Some(target), None) => Ok(target),
            (None, _) => Err(format!("has an unresolved type `{}`", segments.join("::"))),
            (Some(_), Some(_)) => Err(format!("has an ambiguous type `{}`", segments.join("::"))),
        }
    }

    pub(super) fn module_of(&self, module: &str, segments: &[String]) -> Option<String> {
        let found = self.resolve_path(module, segments, &mut Visited::new());
        match found.into_iter().collect::<Vec<_>>().as_slice() {
            [Target::Module(path)] => Some(path.clone()),
            _ => None,
        }
    }

    fn resolve_path(
        &self,
        module: &str,
        segments: &[String],
        visited: &mut Visited,
    ) -> BTreeSet<Target> {
        let Some((first, rest)) = segments.split_first() else {
            return BTreeSet::new();
        };
        let mut current: BTreeSet<Target> = match first.as_str() {
            "::" => {
                return match rest.split_first() {
                    Some(_) => BTreeSet::from([Target::External(rest.join("::"))]),
                    None => BTreeSet::new(),
                };
            }
            "crate" => BTreeSet::from([Target::Module(String::new())]),
            "self" => BTreeSet::from([Target::Module(module.to_owned())]),
            "super" => {
                let mut parent = super::split(module);
                if parent.pop().is_none() {
                    return BTreeSet::new();
                }
                BTreeSet::from([Target::Module(parent.join("::"))])
            }
            name => {
                let visible = self.visible(module, name, visited);
                if !visible.is_empty() {
                    visible
                } else if rest.is_empty() {
                    if PRIMITIVES.contains(&name) {
                        BTreeSet::from([Target::Primitive])
                    } else if let Some((_, path)) =
                        PRELUDE.iter().find(|(prelude, _)| *prelude == name)
                    {
                        BTreeSet::from([Target::External((*path).to_owned())])
                    } else {
                        BTreeSet::new()
                    }
                } else {
                    BTreeSet::from([Target::External(name.to_owned())])
                }
            }
        };
        for segment in rest {
            let mut next = BTreeSet::new();
            for target in current {
                match target {
                    Target::Module(owner) if segment == "super" => {
                        let mut parent = super::split(&owner);
                        if parent.pop().is_some() {
                            next.insert(Target::Module(parent.join("::")));
                        }
                    }
                    Target::Module(owner) if segment == "self" => {
                        next.insert(Target::Module(owner));
                    }
                    Target::Module(owner) => next.extend(self.visible(&owner, segment, visited)),
                    Target::External(path) => {
                        next.insert(Target::External(format!("{path}::{segment}")));
                    }
                    Target::Type(_) | Target::Primitive | Target::Trait(_) => {}
                }
            }
            current = next;
        }
        current
    }

    fn visible(&self, module: &str, name: &str, visited: &mut Visited) -> BTreeSet<Target> {
        if !visited.insert((module.to_owned(), name.to_owned())) {
            return BTreeSet::new();
        }
        let mut found = BTreeSet::new();
        let local_module = child(module, name);
        if self.modules.contains_key(&local_module) {
            found.insert(Target::Module(local_module));
        }
        let local_type = full(module, name);
        if self.types.contains_key(&local_type) {
            found.insert(Target::Type(local_type.clone()));
        }
        if self.traits.contains(&local_type) {
            found.insert(Target::Trait(local_type));
        }
        let Some(current) = self.modules.get(module) else {
            return found;
        };
        for target in current.imports.get(name).into_iter().flatten() {
            found.extend(self.resolve_path(module, target, visited));
        }
        if found.is_empty() {
            for glob in &current.globs {
                for owner in self.resolve_path(module, glob, visited) {
                    match owner {
                        Target::Module(owner) => found.extend(self.visible(&owner, name, visited)),
                        Target::External(path) => {
                            found.insert(Target::External(format!("{path}::{name}")));
                        }
                        Target::Type(_) | Target::Primitive | Target::Trait(_) => {}
                    }
                }
            }
        }
        found
    }

    pub(super) fn const_visible(&self, module: &str, name: &str) -> bool {
        let is_const = |owner: &str, name: &str| {
            let path = full(owner, name);
            self.values.iter().any(|(value, _)| *value == path)
        };
        if is_const(module, name) {
            return true;
        }
        let Some(current) = self.modules.get(module) else {
            return false;
        };
        current.imports.get(name).into_iter().flatten().any(|target| {
            matches!(target.as_slice(), [prefix @ .., original]
                if !prefix.is_empty()
                    && self.module_of(module, prefix).is_some_and(|owner| is_const(&owner, original)))
        })
    }
}
