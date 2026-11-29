pub(crate) fn has_credential_marker(text: &str) -> bool {
    has_credential_marker_bytes(text.as_bytes())
}

pub(super) fn has_credential_marker_bytes(bytes: &[u8]) -> bool {
    let (full, folded) = crate::go_text::credential_key_forms(bytes);
    full.contains("clientsecret") || folded.contains("clientsecret")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_marker_screens_unicode_case_variants() {
        assert!(has_credential_marker("CLİENTSECRET"));
        assert!(has_credential_marker("CLIENTSECRET K"));
        assert!(has_credential_marker("clientſecret"));
        assert!(!has_credential_marker("public"));
    }
}
