use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};

const ACCESSORS: &[&str] = &[
    "receipt_detail",
    "own_receipt_detail",
    "unchecked_receipt_detail",
    "clean_absence_proof",
    "classified_source",
    "absence_sources",
    "message_id_absence_sources",
    "empty_absence_sources",
    "database_absence_sources",
    "glb_absence_sources",
    "bad_request_absence_sources",
    "declared_failure_sources",
    "declared_status_sources",
    "no_response_allows",
    "check_receipt_refusal",
    "retaining_response_proof",
    "absence_receipt",
    "absence_layer",
    "renewal_rejection",
    "fallback_sources",
    "write_unauthorized_sources",
    "missing_detail_sources",
    "bucket_absence",
    "use_absence",
    "use_message_absence",
    "toggle_continuation",
    "continuation",
    "map_terminal",
    "map_preflight",
    "retaining_response_mapping",
    "retaining_response_chain",
];

#[derive(Default)]
struct Callers {
    current: Option<String>,
    found: BTreeSet<(String, String)>,
    helpers: BTreeSet<(String, String)>,
    unscoped: BTreeSet<String>,
    untracked_wrappers: BTreeSet<String>,
}

impl Callers {
    fn record(&mut self, name: &str) {
        if let Some(function) = &self.current {
            if ACCESSORS.contains(&name) {
                self.found.insert((function.clone(), name.to_owned()));
            }
            if [
                "map_terminal",
                "map_preflight",
                "retaining_response_mapping",
                "retaining_response_chain",
            ]
            .contains(&name)
            {
                self.helpers.insert((function.clone(), name.to_owned()));
            }
        }
    }

    fn tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<_> = tokens.into_iter().collect();
        for (index, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Ident(name) => {
                    let method = index > 0
                        && matches!(&tokens[index - 1], TokenTree::Punct(punct) if punct.as_char() == '.');
                    let call = tokens.get(index + 1).is_some_and(|next| matches!(next, TokenTree::Group(group) if group.delimiter() == proc_macro2::Delimiter::Parenthesis));
                    let generic = tokens.get(index + 1).is_some_and(
                        |next| matches!(next, TokenTree::Punct(punct) if punct.as_char() == ':'),
                    );
                    if call || (method && generic) {
                        self.record(&name.to_string());
                    }
                }
                TokenTree::Group(group) => self.tokens(group.stream()),
                _ => {}
            }
        }
    }
}

#[derive(Default)]
struct ReturnsRefusal(bool);

impl<'ast> Visit<'ast> for ReturnsRefusal {
    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Refused" || segment.ident == "LookupFailure")
        {
            self.0 = true;
        }
        visit::visit_type_path(self, path);
    }
}

impl Callers {
    fn check_wrapper(&mut self, name: &str, output: &syn::ReturnType) {
        let mut result = ReturnsRefusal::default();
        result.visit_return_type(output);
        if result.0 && !ACCESSORS.contains(&name) {
            self.untracked_wrappers.insert(name.to_owned());
        }
    }
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && matches!(&attr.meta, syn::Meta::List(list) if list.tokens.to_string() == "test")
    })
}

impl<'ast> Visit<'ast> for Callers {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if !test_only(&module.attrs) {
            visit::visit_item_mod(self, module);
        }
    }

    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        if test_only(&function.attrs) {
            return;
        }
        self.check_wrapper(&function.sig.ident.to_string(), &function.sig.output);
        let old = self.current.replace(function.sig.ident.to_string());
        visit::visit_block(self, &function.block);
        self.current = old;
    }

    fn visit_impl_item_fn(&mut self, function: &'ast syn::ImplItemFn) {
        if test_only(&function.attrs) {
            return;
        }
        self.check_wrapper(&function.sig.ident.to_string(), &function.sig.output);
        let old = self.current.replace(function.sig.ident.to_string());
        visit::visit_block(self, &function.block);
        self.current = old;
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.record(&call.method.to_string());
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if path.path.segments.len() > 1
            && let Some(segment) = path.path.segments.last()
        {
            self.record(&segment.ident.to_string());
        }
        visit::visit_expr_path(self, path);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func
            && let Some(segment) = path.path.segments.last()
        {
            self.record(&segment.ident.to_string());
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if self.current.is_some() {
            self.tokens(mac.tokens.clone());
        } else {
            self.current = Some("<unscoped-macro>".to_owned());
            self.tokens(mac.tokens.clone());
            self.current = None;
            for (function, accessor) in &self.found {
                if function == "<unscoped-macro>" {
                    self.unscoped.insert(accessor.clone());
                }
            }
            self.found
                .retain(|(function, _)| function != "<unscoped-macro>");
        }
    }
}

fn sources(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        assert!(
            !entry.file_type().unwrap().is_symlink(),
            "symlink in scanned source tree: {}",
            path.display()
        );
        if path.is_dir() {
            if path.file_name().unwrap() != "tests" {
                sources(&path, files);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs")
            && path.file_name().is_some_and(|name| {
                name != "tests.rs" && !name.to_string_lossy().ends_with("_tests.rs")
            })
        {
            files.push(path);
        }
    }
}

#[derive(Default)]
struct RegressionNames(BTreeSet<String>);

impl<'ast> Visit<'ast> for RegressionNames {
    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        if function.attrs.iter().any(|attr| {
            attr.path()
                .segments
                .last()
                .is_some_and(|part| part.ident == "test")
        }) {
            self.0.insert(function.sig.ident.to_string());
        }
        visit::visit_item_fn(self, function);
    }
}

fn all_rust_sources(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        assert!(
            !entry.file_type().unwrap().is_symlink(),
            "symlink in scanned source tree: {}",
            path.display()
        );
        if path.is_dir() {
            all_rust_sources(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

#[test]
fn receipt_accessor_callers_match_inventory() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let mut actual = BTreeSet::new();
    let mut helper_calls = BTreeSet::new();
    for path in files {
        let source = std::fs::read_to_string(&path).unwrap();
        let syntax =
            syn::parse_file(&source).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let mut scan = Callers::default();
        scan.visit_file(&syntax);
        assert!(
            scan.untracked_wrappers.is_empty(),
            "untracked typed wrappers in {}: {:?}",
            path.display(),
            scan.untracked_wrappers
        );
        assert!(
            scan.unscoped.is_empty(),
            "unscoped accessor in {}: {:?}",
            path.display(),
            scan.unscoped
        );
        let relative = path.strip_prefix(&root).unwrap().display();
        for (function, helper) in scan.helpers {
            helper_calls.insert(format!("{relative}|{function}|{helper}"));
        }
        for (function, accessor) in scan.found {
            actual.insert(format!("{relative}|{function}|{accessor}"));
        }
    }
    let mut expected = BTreeSet::new();
    let mut explicit = BTreeMap::new();
    for line in include_str!("caller_inventory.txt")
        .lines()
        .filter(|line| !line.is_empty())
    {
        let (caller, verdict) = line.rsplit_once('|').unwrap();
        assert!(
            expected.insert(caller.to_owned()),
            "duplicate caller {caller}"
        );
        if let Some(helper) = verdict.strip_prefix("helper:") {
            let (helper, test) = helper.split_once(':').expect("helper regression required");
            let (function, _) = caller.rsplit_once('|').unwrap();
            assert!(
                helper_calls.contains(&format!("{function}|{helper}"))
                    || function.ends_with(&format!("|{helper}")),
                "missing helper for {caller}"
            );
            explicit.insert(caller.to_owned(), test.to_owned());
        } else {
            let test = verdict
                .strip_prefix("explicit:")
                .expect("invalid inventory verdict");
            assert!(!test.is_empty(), "missing regression name for {caller}");
            explicit.insert(caller.to_owned(), test.to_owned());
        }
    }
    let mut test_files = Vec::new();
    all_rust_sources(&root, &mut test_files);
    all_rust_sources(&root.parent().unwrap().join("tests"), &mut test_files);
    let mut names = RegressionNames::default();
    for path in test_files {
        let source = std::fs::read_to_string(&path).unwrap();
        let syntax =
            syn::parse_file(&source).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        names.visit_file(&syntax);
    }
    for (caller, tests) in explicit {
        for test in tests.split(',') {
            assert!(
                names.0.contains(test),
                "missing regression {test} for {caller}"
            );
        }
    }
    let added: Vec<_> = actual.difference(&expected).collect();
    let removed: Vec<_> = expected.difference(&actual).collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "unlisted: {added:#?}; stale: {removed:#?}"
    );
}

#[test]
fn caller_scan_detects_macro_and_associated_accessors() {
    let syntax = syn::parse_file(
        r#"
        fn direct() { value.absence_sources(target); }
        fn macro_body() { guarded_poll!(state, { let continuation = value.continuation; value.use_absence(target); }); }
        fn associated() { let _lookup = Error::receipt_detail; }
        fn new_wrapper() -> Result<(), Refused> { todo!() }
        #[cfg(test)] mod tests { fn ignored() { value.receipt_detail(); } }
    "#,
    )
    .unwrap();
    let mut callers = Callers::default();
    callers.visit_file(&syntax);
    assert_eq!(
        callers.untracked_wrappers,
        BTreeSet::from(["new_wrapper".to_owned()])
    );
    assert_eq!(
        callers.found,
        BTreeSet::from([
            ("direct".to_owned(), "absence_sources".to_owned()),
            ("macro_body".to_owned(), "use_absence".to_owned()),
            ("associated".to_owned(), "receipt_detail".to_owned()),
        ])
    );
}

#[test]
fn caller_scan_rejects_unscoped_macro_accessors() {
    let syntax = syn::parse_file(
        r#"
        macro_rules! hidden { () => { value.absence_sources(target) }; }
    "#,
    )
    .unwrap();
    let mut callers = Callers::default();
    callers.visit_file(&syntax);
    assert_eq!(
        callers.unscoped,
        BTreeSet::from(["absence_sources".to_owned()])
    );
}
