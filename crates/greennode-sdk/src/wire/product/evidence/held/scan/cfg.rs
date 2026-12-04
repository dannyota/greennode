use super::Config;

fn cfg_predicate(meta: &syn::Meta, config: Config) -> Result<bool, String> {
    let nested = |list: &syn::MetaList| {
        list.parse_args_with(
            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
        )
        .map_err(|_| "a cfg list could not be parsed".to_owned())
    };
    match meta {
        syn::Meta::Path(path) => match path.get_ident().map(ToString::to_string).as_deref() {
            Some("test") => Ok(false),
            Some("unix") => Ok(config.platform == "unix"),
            Some("windows") => Ok(config.platform == "windows"),
            Some("debug_assertions") => Ok(config.debug),
            _ => Err("an unknown cfg predicate".to_owned()),
        },
        syn::Meta::NameValue(value) if value.path.is_ident("feature") => match &value.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(name),
                ..
            }) if name.value() == "test-support" => Ok(config.test_support),
            _ => Err("an unknown cfg feature".to_owned()),
        },
        syn::Meta::List(list) if list.path.is_ident("any") => {
            let items = nested(list)?;
            let mut any = false;
            for item in &items {
                any |= cfg_predicate(item, config)?;
            }
            Ok(any)
        }
        syn::Meta::List(list) if list.path.is_ident("all") => {
            let items = nested(list)?;
            let mut all = true;
            for item in &items {
                all &= cfg_predicate(item, config)?;
            }
            Ok(all)
        }
        syn::Meta::List(list) if list.path.is_ident("not") => match nested(list)?.first() {
            Some(item) if nested(list)?.len() == 1 => Ok(!cfg_predicate(item, config)?),
            _ => Err("a cfg `not` needs one predicate".to_owned()),
        },
        _ => Err("an unsupported cfg predicate".to_owned()),
    }
}

pub(super) fn active(attrs: &[syn::Attribute], config: Config) -> Result<bool, String> {
    let mut active = true;
    for attr in attrs {
        if attr.path().is_ident("cfg") {
            let meta = attr
                .parse_args::<syn::Meta>()
                .map_err(|_| "a cfg attribute could not be parsed".to_owned())?;
            active &= cfg_predicate(&meta, config)?;
        } else if attr.path().is_ident("cfg_attr") {
            let parts = attr
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .map_err(|_| "a cfg_attr attribute could not be parsed".to_owned())?;
            let mut parts = parts.iter();
            let predicate = parts
                .next()
                .ok_or_else(|| "a cfg_attr has no predicate".to_owned())?;
            cfg_predicate(predicate, config)?;
            for attached in parts {
                let lint = ["allow", "expect", "warn", "deny"]
                    .iter()
                    .any(|name| attached.path().is_ident(name));
                let flow_serde = match attached {
                    syn::Meta::List(list) if list.path.is_ident("derive") => list
                        .parse_args_with(
                            syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
                        )
                        .is_ok_and(|paths| {
                            paths.len() == 1 && paths[0].is_ident("Serialize")
                                || paths.len() == 1
                                    && paths[0].segments.len() == 2
                                    && paths[0].segments[0].ident == "serde"
                                    && paths[0].segments[1].ident == "Serialize"
                        }),
                    syn::Meta::List(list) if list.path.is_ident("serde") => list
                        .parse_args_with(
                            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                        )
                        .is_ok_and(|attributes| {
                            !attributes.is_empty()
                                && attributes.iter().all(|attribute| match attribute {
                                    syn::Meta::Path(path) => path.is_ident("skip") || path.is_ident("skip_serializing") || path.is_ident("untagged") || path.is_ident("transparent"),
                                    syn::Meta::NameValue(value) => match &value.value {
                                        syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(text), .. }) => {
                                            value.path.is_ident("rename") && !text.value().is_empty()
                                                || value.path.is_ident("remote") && text.value() == "Self"
                                        }
                                        _ => false,
                                    },
                                    _ => false,
                                })
                        }),
                    _ => false,
                };
                if !lint && !flow_serde {
                    return Err("a cfg_attr attaching an unsupported attribute".to_owned());
                }
            }
        }
    }
    Ok(active)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditional_serde_attributes_allow_only_supported_forms() {
        let config = Config {
            platform: "unix",
            test_support: true,
            debug: false,
        };
        let safe: syn::ItemStruct = syn::parse_str(r#"#[cfg_attr(any(test, feature = "test-support"), serde(remote = "Self"))] struct Safe;"#).unwrap();
        let unsafe_remote: syn::ItemStruct = syn::parse_str(r#"#[cfg_attr(any(test, feature = "test-support"), serde(remote = "Other"))] struct UnsafeRemote;"#).unwrap();
        let unsafe_serde: syn::ItemStruct = syn::parse_str(r#"#[cfg_attr(any(test, feature = "test-support"), serde(flatten))] struct UnsafeSerde;"#).unwrap();
        assert!(active(&safe.attrs, config).is_ok());
        assert!(active(&unsafe_remote.attrs, config).is_err());
        assert!(active(&unsafe_serde.attrs, config).is_err());
    }
}
