use proc_macro2::{TokenStream, TokenTree};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use syn::visit::Visit;

fn tokens_contain(stream: TokenStream, target: &str) -> bool {
    stream.into_iter().any(|token| match token {
        TokenTree::Ident(ident) => ident == target,
        TokenTree::Group(group) => tokens_contain(group.stream(), target),
        _ => false,
    })
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Meta>()
                .is_ok_and(|meta| matches!(meta, syn::Meta::Path(path) if path.is_ident("test")))
    })
}

fn unit_argument(stream: TokenStream) -> bool {
    let first: Vec<_> = stream
        .into_iter()
        .take_while(|token| !matches!(token, TokenTree::Punct(punct) if punct.as_char() == ','))
        .collect();
    matches!(first.as_slice(), [TokenTree::Punct(reference), TokenTree::Group(group)] if reference.as_char() == '&' && group.delimiter() == proc_macro2::Delimiter::Parenthesis && group.stream().is_empty())
}

fn registration_in_tokens(stream: TokenStream, input: Option<&str>, unit: bool) -> bool {
    let mut tokens = stream.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Ident(name)
                if [
                    "record_origin_input",
                    "record_origins",
                    "record_origins_unset",
                ]
                .iter()
                .any(|expected| name == *expected) =>
            {
                if matches!(tokens.peek(), Some(TokenTree::Punct(punct)) if punct.as_char() == '!')
                {
                    tokens.next();
                }
                if let Some(TokenTree::Group(args)) = tokens.peek()
                    && (input.is_some_and(|input| tokens_contain(args.stream(), input))
                        || unit && name == "record_origin_input" && unit_argument(args.stream()))
                {
                    return true;
                }
            }
            TokenTree::Group(group) if registration_in_tokens(group.stream(), input, unit) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

struct Calls<'a> {
    input: Option<&'a str>,
    unit: bool,
    found: bool,
}

impl<'ast> Visit<'ast> for Calls<'_> {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "record_origin_input" {
            struct InputUse<'a> {
                name: &'a str,
                found: bool,
            }
            impl<'ast> Visit<'ast> for InputUse<'_> {
                fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
                    self.found |= path
                        .path
                        .segments
                        .first()
                        .is_some_and(|segment| segment.ident == self.name);
                    syn::visit::visit_expr_path(self, path);
                }
            }
            if let Some(name) = self.input {
                let mut use_input = InputUse { name, found: false };
                for argument in &call.args {
                    use_input.visit_expr(argument);
                }
                self.found |= use_input.found;
            }
            self.found |= self.unit && call.args.first().is_some_and(|argument| matches!(argument, syn::Expr::Reference(reference) if matches!(reference.expr.as_ref(), syn::Expr::Tuple(tuple) if tuple.elems.is_empty())));
        }
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let direct = mac.path.segments.last().is_some_and(|name| {
            ["record_origins", "record_origins_unset"]
                .iter()
                .any(|expected| name.ident == *expected)
        });
        self.found |= direct
            && self
                .input
                .is_some_and(|input| tokens_contain(mac.tokens.clone(), input));
        self.found |= registration_in_tokens(mac.tokens.clone(), self.input, self.unit);
    }
}

#[derive(Default)]
struct Scan {
    path: PathBuf,
    missing: Vec<String>,
    used_macros: BTreeSet<String>,
    definitions: BTreeMap<String, Vec<TokenStream>>,
}

impl<'ast> Visit<'ast> for Scan {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !test_only(&item.attrs) {
            syn::visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if item.mac.path.is_ident("macro_rules")
            && !test_only(&item.attrs)
            && let Some(name) = &item.ident
        {
            self.definitions
                .entry(name.to_string())
                .or_default()
                .push(item.mac.tokens.clone());
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if test_only(&item.attrs) || item.trait_.is_some() {
            return;
        }
        let syn::Type::Path(owner) = item.self_ty.as_ref() else {
            return;
        };
        if !owner
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Client")
        {
            return;
        }
        for member in &item.items {
            match member {
                syn::ImplItem::Fn(method)
                    if matches!(method.vis, syn::Visibility::Public(_))
                        && !test_only(&method.attrs) =>
                {
                    let input = method.sig.inputs.iter().find_map(|argument| match argument {
                        syn::FnArg::Typed(argument) => {
                            let ty = match argument.ty.as_ref() {
                                syn::Type::Reference(reference) => reference.elem.as_ref(),
                                ty => ty,
                            };
                            let named_input = matches!(argument.pat.as_ref(), syn::Pat::Ident(name) if name.ident == "input");
                            let input_type = matches!(ty, syn::Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident.to_string().ends_with("Input")));
                            (named_input || input_type).then(|| match argument.pat.as_ref() {
                                syn::Pat::Ident(name) => Some(name.ident.to_string()),
                                _ => None,
                            })
                        },
                        _ => None,
                    });
                    if let Some(input) = input {
                        let unit = input.as_ref().is_none_or(|name| name.starts_with('_'));
                        let mut calls = Calls {
                            input: input.as_deref(),
                            unit,
                            found: false,
                        };
                        calls.visit_block(&method.block);
                        if !calls.found {
                            self.missing.push(format!(
                                "{}: {}",
                                self.path.display(),
                                method.sig.ident
                            ));
                        }
                    }
                }
                syn::ImplItem::Macro(mac) => {
                    if let Some(name) = mac.mac.path.segments.last() {
                        self.used_macros.insert(name.ident.to_string());
                    }
                }
                _ => {}
            }
        }
    }
}

fn scan_tree(root: &Path, scan: &mut Scan) {
    for entry in std::fs::read_dir(root).expect("read SDK source directory") {
        let entry = entry.expect("read SDK source entry");
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "tests") {
                scan_tree(&path, scan);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs")
            && !path.file_name().is_some_and(|name| {
                name == "tests.rs" || name.to_string_lossy().ends_with("_tests.rs")
            })
        {
            let source = std::fs::read_to_string(&path).expect("read SDK source file");
            let file = syn::parse_file(&source).expect("parse SDK source file");
            scan.path = path;
            scan.visit_file(&file);
        }
    }
}

#[test]
fn public_client_input_operations_register_origins() {
    let mut scan = Scan::default();
    scan_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut scan,
    );
    for name in &scan.used_macros {
        if let Some(definitions) = scan.definitions.get(name) {
            for tokens in definitions {
                if tokens_contain(tokens.clone(), "pub")
                    && tokens_contain(tokens.clone(), "async")
                    && tokens_contain(tokens.clone(), "input")
                    && !registration_in_tokens(tokens.clone(), Some("input"), true)
                {
                    scan.missing.push(format!("macro {name}"));
                }
            }
        }
    }
    scan.missing.sort();
    assert!(
        scan.missing.is_empty(),
        "missing origin registration: {}",
        scan.missing.join(", ")
    );
}

#[test]
fn registration_scan_requires_the_operation_input() {
    let valid: TokenStream =
        "finish!(op, async { self.session.record_origin_input(&input, None); })"
            .parse()
            .unwrap();
    let unrelated: TokenStream =
        "finish!(op, async { self.session.record_origin_input(&other, None); })"
            .parse()
            .unwrap();
    let unit: TokenStream =
        "finish!(op, async { self.session.record_origin_input(&(), Some(&())); })"
            .parse()
            .unwrap();
    let generated: TokenStream = "pub async fn $method(&self, input: $input) { finish!(op, async { record_origins!(self.session, input, $input; name); }) }".parse().unwrap();
    assert!(registration_in_tokens(valid, Some("input"), false));
    assert!(!registration_in_tokens(unrelated, Some("input"), false));
    assert!(!registration_in_tokens(unit.clone(), Some("input"), false));
    assert!(registration_in_tokens(unit, None, true));
    assert!(registration_in_tokens(generated, Some("input"), false));
    let removed: TokenStream = "record_origins_body!(self.session, input, Input; field)"
        .parse()
        .unwrap();
    assert!(!registration_in_tokens(removed, Some("input"), false));
}
