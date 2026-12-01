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
                if !lint {
                    return Err("a cfg_attr attaching a non-lint attribute".to_owned());
                }
            }
        }
    }
    Ok(active)
}
