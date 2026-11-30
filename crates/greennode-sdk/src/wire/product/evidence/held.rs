use super::{Evidence, SentCredentials, Source};

#[derive(Clone, Copy)]
pub(crate) enum HeldRoles {
    All,
    Transport,
    WithoutOperationPasswords,
}

pub(crate) struct HeldEvidence(Evidence);

impl Clone for HeldEvidence {
    fn clone(&self) -> Self {
        Self(Evidence::from_credentials(&self.0.credentials))
    }
}

impl std::fmt::Debug for HeldEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HeldEvidence([redacted])")
    }
}

pub(crate) trait Redactor {
    fn text_reflects(&self, text: &str) -> bool;
    fn id_reflects(&self, text: &str) -> bool;
    fn can_retain_partial(&self) -> bool;
}

impl Redactor for Evidence {
    fn text_reflects(&self, text: &str) -> bool {
        Evidence::text_reflects(self, text)
    }

    fn id_reflects(&self, text: &str) -> bool {
        Evidence::id_reflects(self, text)
    }

    fn can_retain_partial(&self) -> bool {
        Evidence::can_retain_partial(self)
    }
}

impl Redactor for HeldEvidence {
    fn text_reflects(&self, text: &str) -> bool {
        !self.complete() || self.0.text_reflects(text)
    }

    fn id_reflects(&self, text: &str) -> bool {
        !self.complete() || self.0.id_reflects(text)
    }

    fn can_retain_partial(&self) -> bool {
        self.complete() && self.0.can_retain_partial()
    }
}

impl Evidence {
    pub(crate) fn held(&self, roles: HeldRoles) -> HeldEvidence {
        let incomplete = self.credentials.has_incomplete_signin()
            || crate::wire::product::exit::incomplete_evidence()
            || self.credentials.shared_index().incomplete();
        let mut credentials = match roles {
            HeldRoles::All => self.credentials.detached(),
            HeldRoles::Transport => self.credentials.transport_only().detached(),
            HeldRoles::WithoutOperationPasswords => self
                .credentials
                .filtered(|_, source| source != Source::OperationPassword)
                .detached(),
        };
        if incomplete {
            credentials.mark_incomplete_signin();
        }
        HeldEvidence(Self::from_credentials(&credentials))
    }
}

impl HeldEvidence {
    fn complete(&self) -> bool {
        !self.0.credentials.has_incomplete_signin()
    }

    pub(crate) fn credentials(&self) -> &SentCredentials {
        &self.0.credentials
    }

    pub(crate) fn credential_forms_reflect(&self, text: &str) -> bool {
        !self.complete()
            || crate::wire::product::response::reflects_credential_forms(text, self.credentials())
    }

    #[cfg(test)]
    pub(crate) fn holds_receipts(&self) -> bool {
        self.0.guard_checkpoint() != 0 || !self.0.cached_checks().is_empty()
    }

    #[cfg(test)]
    pub(crate) fn mark_incomplete(&mut self) {
        self.0.mark_incomplete();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    fn sources(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(root, &path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let relative = path.strip_prefix(root).unwrap().with_extension("");
                let module = relative
                    .iter()
                    .map(|part| part.to_string_lossy().into_owned())
                    .filter(|part| part != "mod" && part != "lib")
                    .collect::<Vec<_>>()
                    .join("::");
                out.push((module, std::fs::read_to_string(path).unwrap()));
            }
        }
    }

    const OPERATIONAL_HOLDERS: &[(&str, &str)] = &[
        (
            "HeldEvidence",
            "the detached, fail-closed redaction copy that public values hold",
        ),
        (
            "Session",
            "the client's configured credentials and sign-in state, owned by configuration rather than an operation scope",
        ),
        (
            "Attempt",
            "the monitor quota ledger's detached evidence for reconciling an unconfirmed order",
        ),
    ];

    struct Definition {
        name: String,
        module: String,
        public: bool,
        types: BTreeSet<String>,
        imports: BTreeMap<String, String>,
    }

    fn type_words(body: &str, tuple: bool) -> BTreeSet<String> {
        body.lines()
            .map(str::trim_start)
            .filter(|line| !line.starts_with("//") && !line.starts_with("#["))
            .filter_map(|line| {
                if tuple {
                    Some(line)
                } else if let Some((_, types)) = line.split_once(':') {
                    Some(types)
                } else {
                    line.split_once('(').map(|(_, types)| types)
                }
            })
            .flat_map(|types| types.split(|c: char| !(c.is_alphanumeric() || c == '_')))
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn resolve(module: &str, path: &str) -> String {
        let mut segments: Vec<&str> = if path.starts_with("crate::") || path == "crate" {
            Vec::new()
        } else {
            module
                .split("::")
                .filter(|segment| !segment.is_empty())
                .collect()
        };
        for segment in path.split("::") {
            match segment {
                "crate" | "self" | "" => {}
                "super" => {
                    segments.pop();
                }
                other => segments.push(other),
            }
        }
        segments.join("::")
    }

    fn split_top(list: &str) -> Vec<&str> {
        let (mut depth, mut start, mut parts) = (0, 0, Vec::new());
        for (index, ch) in list.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(&list[start..index]);
                    start = index + 1;
                }
                _ => {}
            }
        }
        parts.push(&list[start..]);
        parts
    }

    fn expand(module: &str, prefix: &str, tree: &str, out: &mut BTreeMap<String, String>) {
        let tree = tree.trim();
        if tree.is_empty() {
            return;
        }
        if let Some(open) = tree.find('{') {
            let head = tree[..open].trim_end_matches("::");
            let inner = tree[open + 1..].trim_end().trim_end_matches('}');
            let prefix = [prefix, head]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("::");
            for part in split_top(inner) {
                expand(module, &prefix, part, out);
            }
            return;
        }
        let (path, alias) = tree
            .split_once(" as ")
            .map_or((tree, None), |(path, alias)| {
                (path.trim(), Some(alias.trim()))
            });
        let full = [prefix, path]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("::");
        let Some((parent, name)) = full.rsplit_once("::") else {
            return;
        };
        let name = alias.unwrap_or(name);
        if name != "self" && name != "_" {
            out.insert(name.to_owned(), resolve(module, parent));
        }
    }

    fn holders(files: &[(String, String)], exceptions: &[(&str, &str)]) -> Vec<String> {
        let item = regex_lite::Regex::new(
            r"(?m)^(pub(?:\([^)\n]*\))? )?(?:struct|enum) (\w+)[^;{(\n]*(?:;|\{\s*\}|\{((?s:.*?))^\}|\(((?s:.*?))\);)",
        )
        .unwrap();
        let import =
            regex_lite::Regex::new(r"(?m)^\s*(?:pub(?:\([^)\n]*\))? )?use ((?s:[^;]*));").unwrap();
        let mut definitions = Vec::new();
        for (module, file) in files {
            let mut imports = BTreeMap::new();
            for found in import.captures_iter(file) {
                expand(module, "", &found[1], &mut imports);
            }
            for found in item.captures_iter(file) {
                let types = match (found.get(3), found.get(4)) {
                    (Some(body), _) => type_words(body.as_str(), false),
                    (None, Some(body)) => type_words(body.as_str(), true),
                    (None, None) => BTreeSet::new(),
                };
                definitions.push(Definition {
                    name: found[2].to_owned(),
                    module: module.clone(),
                    public: found
                        .get(1)
                        .is_some_and(|visibility| visibility.as_str() == "pub "),
                    types,
                    imports: imports.clone(),
                });
            }
        }
        let targets = |from: &Definition, name: &str| -> Vec<usize> {
            let named = || {
                definitions
                    .iter()
                    .enumerate()
                    .filter(move |(_, candidate)| candidate.name == name)
            };
            if let Some(module) = from.imports.get(name) {
                let imported: Vec<_> = named()
                    .filter(|(_, candidate)| candidate.module == *module)
                    .map(|(index, _)| index)
                    .collect();
                if !imported.is_empty() {
                    return imported;
                }
            }
            let local: Vec<_> = named()
                .filter(|(_, candidate)| candidate.module == from.module)
                .map(|(index, _)| index)
                .collect();
            if local.is_empty() {
                named().map(|(index, _)| index).collect()
            } else {
                local
            }
        };
        let allowed = |name: &str| exceptions.iter().any(|(allowed, _)| *allowed == name);
        let mut reached: Vec<(usize, String)> = definitions
            .iter()
            .enumerate()
            .filter(|(_, definition)| definition.public)
            .map(|(index, definition)| (index, definition.name.clone()))
            .collect();
        let mut index = 0;
        while let Some((current, path)) = reached.get(index).cloned() {
            index += 1;
            let definition = &definitions[current];
            if allowed(&definition.name) {
                continue;
            }
            for word in &definition.types {
                for other in targets(definition, word) {
                    if !reached.iter().any(|(seen, _)| *seen == other) {
                        reached.push((other, format!("{path} > {}", definitions[other].name)));
                    }
                }
            }
        }
        reached
            .into_iter()
            .filter(|(current, _)| {
                let definition = &definitions[*current];
                !allowed(&definition.name)
                    && (definition.types.contains("Evidence")
                        || definition.types.contains("SentCredentials"))
            })
            .map(|(_, path)| path)
            .collect()
    }

    #[test]
    fn public_types_hold_only_detached_redaction_evidence() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &root, &mut files);
        let unexpected = holders(&files, OPERATIONAL_HOLDERS);
        assert!(unexpected.is_empty(), "{unexpected:?}");
        for (name, _) in OPERATIONAL_HOLDERS {
            let others: Vec<_> = OPERATIONAL_HOLDERS
                .iter()
                .copied()
                .filter(|(other, _)| other != name)
                .collect();
            let needed = holders(&files, &others)
                .iter()
                .any(|path| path == name || path.ends_with(&format!(" > {name}")));
            assert!(needed, "{name}");
        }
    }

    #[test]
    fn an_indirect_restricted_holder_is_found() {
        let source = "pub struct Output {\n    helper: Helper,\n}\n\npub(crate) struct Helper {\n    nested: Nested,\n}\n\npub(super) struct Nested(Evidence);\n\npub struct Clean {\n    evidence: HeldEvidence,\n}\n";
        assert_eq!(
            holders(&[("output".to_owned(), source.to_owned())], &[]),
            ["Output > Helper > Nested"]
        );
    }
}
