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
        let credentials = match roles {
            HeldRoles::All => self.credentials.detached(),
            HeldRoles::Transport => self.credentials.transport_only().detached(),
            HeldRoles::WithoutOperationPasswords => self
                .credentials
                .filtered(|_, source| source != Source::OperationPassword)
                .detached(),
        };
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

    fn sources(dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(std::fs::read_to_string(path).unwrap());
            }
        }
    }

    #[test]
    fn public_types_hold_only_detached_redaction_evidence() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        let item = regex_lite::Regex::new(
            r"(?m)^(pub )?(?:struct|enum) (\w+)[^;{(\n]*(?:;|\{\s*\}|\{((?s:.*?))^\}|\(((?s:.*?))\);)",
        )
        .unwrap();
        let mut bodies: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut reached = Vec::new();
        for file in &files {
            for found in item.captures_iter(file) {
                let name = found[2].to_owned();
                let body = found
                    .get(3)
                    .or_else(|| found.get(4))
                    .map_or("", |body| body.as_str());
                let words = body
                    .lines()
                    .map(str::trim_start)
                    .filter(|line| !line.starts_with("//") && !line.starts_with("#["))
                    .flat_map(|line| line.split(|c: char| !(c.is_alphanumeric() || c == '_')))
                    .filter(|word| !word.is_empty())
                    .map(str::to_owned);
                bodies.entry(name.clone()).or_default().extend(words);
                if found.get(1).is_some() && !reached.contains(&name) {
                    reached.push(name);
                }
            }
        }
        let mut index = 0;
        while let Some(name) = reached.get(index).cloned() {
            index += 1;
            let Some(words) = bodies.get(&name) else {
                continue;
            };
            for word in words {
                if bodies.contains_key(word) && !reached.contains(word) {
                    reached.push(word.clone());
                }
            }
        }
        let holders: Vec<_> = reached
            .iter()
            .filter(|name| {
                bodies.get(*name).is_some_and(|words| {
                    words.contains("Evidence") || words.contains("SentCredentials")
                })
            })
            .collect();
        assert!(holders.is_empty(), "{holders:?}");
    }
}
