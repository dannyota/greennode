use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{Delimiter, Group, Ident, Punct, Spacing, Span, TokenStream, TokenTree};
use syn::parse::{Parse, ParseStream, Parser};

#[derive(Clone)]
enum Matcher {
    Token(TokenTree),
    Group(Delimiter, Vec<Matcher>),
    Fragment(String, String),
    Repeat(Vec<Matcher>, Option<TokenTree>, char),
}

#[derive(Clone)]
enum Template {
    Token(TokenTree),
    Group(Delimiter, Vec<Template>),
    Variable(String),
    Crate,
    Repeat(Vec<Template>, Option<TokenTree>, char),
}

#[derive(Clone)]
enum Fragment {
    Leaf(Vec<TokenTree>),
    Seq(Vec<Fragment>),
}

type Bindings = BTreeMap<String, Fragment>;

pub(super) struct Rule {
    matcher: Vec<Matcher>,
    template: Vec<Template>,
    raw: TokenStream,
}

fn trees(stream: TokenStream) -> Vec<TokenTree> {
    stream.into_iter().collect()
}

fn punct(token: Option<&TokenTree>, expected: char) -> bool {
    matches!(token, Some(TokenTree::Punct(punct)) if punct.as_char() == expected)
}

pub(super) fn rules(body: TokenStream) -> Option<Vec<Rule>> {
    let tokens = trees(body);
    let mut rules = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let TokenTree::Group(matcher) = &tokens[index] else {
            return None;
        };
        if !punct(tokens.get(index + 1), '=') || !punct(tokens.get(index + 2), '>') {
            return None;
        }
        let Some(TokenTree::Group(template)) = tokens.get(index + 3) else {
            return None;
        };
        rules.push(Rule {
            matcher: matchers(&trees(matcher.stream()))?,
            template: templates(&trees(template.stream()))?,
            raw: template.stream(),
        });
        index += 4;
        if punct(tokens.get(index), ';') {
            index += 1;
        }
    }
    Some(rules)
}

fn repetition(tokens: &[TokenTree], at: usize) -> Option<(Option<TokenTree>, char, usize)> {
    let operator = |token: &TokenTree| match token {
        TokenTree::Punct(punct) if matches!(punct.as_char(), '*' | '+' | '?') => {
            Some(punct.as_char())
        }
        _ => None,
    };
    let first = tokens.get(at)?;
    if let Some(operator) = operator(first) {
        return Some((None, operator, 1));
    }
    let operator = operator(tokens.get(at + 1)?)?;
    Some((Some(first.clone()), operator, 2))
}

fn matchers(tokens: &[TokenTree]) -> Option<Vec<Matcher>> {
    let mut out = Vec::new();
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        match token {
            TokenTree::Punct(dollar) if dollar.as_char() == '$' => match tokens.get(index + 1)? {
                TokenTree::Ident(name) => {
                    let Some(TokenTree::Ident(kind)) = tokens.get(index + 3) else {
                        return None;
                    };
                    if !punct(tokens.get(index + 2), ':') {
                        return None;
                    }
                    out.push(Matcher::Fragment(name.to_string(), kind.to_string()));
                    index += 4;
                }
                TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis => {
                    let body = matchers(&trees(group.stream()))?;
                    let (separator, operator, used) = repetition(tokens, index + 2)?;
                    out.push(Matcher::Repeat(body, separator, operator));
                    index += 2 + used;
                }
                _ => return None,
            },
            TokenTree::Group(group) => {
                out.push(Matcher::Group(
                    group.delimiter(),
                    matchers(&trees(group.stream()))?,
                ));
                index += 1;
            }
            other => {
                out.push(Matcher::Token(other.clone()));
                index += 1;
            }
        }
    }
    Some(out)
}

fn templates(tokens: &[TokenTree]) -> Option<Vec<Template>> {
    let mut out = Vec::new();
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        match token {
            TokenTree::Punct(dollar) if dollar.as_char() == '$' => match tokens.get(index + 1)? {
                TokenTree::Ident(name) if name == "crate" => {
                    out.push(Template::Crate);
                    index += 2;
                }
                TokenTree::Ident(name) => {
                    out.push(Template::Variable(name.to_string()));
                    index += 2;
                }
                TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis => {
                    let body = templates(&trees(group.stream()))?;
                    let (separator, operator, used) = repetition(tokens, index + 2)?;
                    out.push(Template::Repeat(body, separator, operator));
                    index += 2 + used;
                }
                _ => return None,
            },
            TokenTree::Group(group) => {
                out.push(Template::Group(
                    group.delimiter(),
                    templates(&trees(group.stream()))?,
                ));
                index += 1;
            }
            other => {
                out.push(Template::Token(other.clone()));
                index += 1;
            }
        }
    }
    Some(out)
}

fn same(left: &TokenTree, right: &TokenTree) -> bool {
    match (left, right) {
        (TokenTree::Ident(left), TokenTree::Ident(right)) => left == right,
        (TokenTree::Punct(left), TokenTree::Punct(right)) => left.as_char() == right.as_char(),
        (TokenTree::Literal(left), TokenTree::Literal(right)) => {
            left.to_string() == right.to_string()
        }
        _ => false,
    }
}

fn consumed_with<T>(
    input: &[TokenTree],
    parse: fn(ParseStream<'_>) -> syn::Result<T>,
) -> Option<usize> {
    let stream: TokenStream = input.iter().cloned().collect();
    let rest = (|stream: ParseStream<'_>| {
        parse(stream)?;
        stream.parse::<TokenStream>()
    })
    .parse2(stream)
    .ok()?;
    input.len().checked_sub(rest.into_iter().count())
}

fn consumed<T: Parse>(input: &[TokenTree]) -> Option<usize> {
    consumed_with(input, T::parse)
}

fn fragment(kind: &str, input: &[TokenTree]) -> Option<usize> {
    match kind {
        "ident" => matches!(input.first()?, TokenTree::Ident(ident) if ident != "_").then_some(1),
        "lifetime" => (punct(input.first(), '\'')
            && matches!(input.get(1), Some(TokenTree::Ident(_))))
        .then_some(2),
        "tt" => input.first().map(|_| 1),
        "literal" => match input.first()? {
            TokenTree::Literal(_) => Some(1),
            TokenTree::Ident(ident) if ident == "true" || ident == "false" => Some(1),
            TokenTree::Punct(minus) if minus.as_char() == '-' => {
                matches!(input.get(1), Some(TokenTree::Literal(_))).then_some(2)
            }
            _ => None,
        },
        "ty" => consumed::<syn::Type>(input),
        "path" => consumed::<syn::Path>(input),
        "expr" => consumed::<syn::Expr>(input),
        "meta" => consumed::<syn::Meta>(input),
        "vis" => consumed::<syn::Visibility>(input),
        "block" => consumed::<syn::Block>(input),
        "item" => consumed::<syn::Item>(input),
        "stmt" => consumed::<syn::Stmt>(input),
        "pat" | "pat_param" => consumed_with(input, syn::Pat::parse_single),
        _ => None,
    }
}

type Continuation<'a> = dyn FnMut(usize, Bindings) -> Option<Bindings> + 'a;

fn match_seq(
    matchers: &[Matcher],
    input: &[TokenTree],
    position: usize,
    bindings: Bindings,
    next: &mut Continuation<'_>,
) -> Option<Bindings> {
    let Some((first, rest)) = matchers.split_first() else {
        return next(position, bindings);
    };
    match first {
        Matcher::Token(token) => {
            if input.get(position).is_some_and(|found| same(found, token)) {
                match_seq(rest, input, position + 1, bindings, next)
            } else {
                None
            }
        }
        Matcher::Group(delimiter, inner) => {
            let Some(TokenTree::Group(group)) = input.get(position) else {
                return None;
            };
            if group.delimiter() != *delimiter {
                return None;
            }
            let contents = trees(group.stream());
            let bindings = match_seq(inner, &contents, 0, bindings, &mut |end, bindings| {
                (end == contents.len()).then_some(bindings)
            })?;
            match_seq(rest, input, position + 1, bindings, next)
        }
        Matcher::Fragment(name, kind) => {
            let length = fragment(kind, input.get(position..)?)?;
            let mut bindings = bindings;
            bindings.insert(
                name.clone(),
                Fragment::Leaf(input.get(position..position + length)?.to_vec()),
            );
            match_seq(rest, input, position + length, bindings, next)
        }
        Matcher::Repeat(body, separator, operator) => repeat(
            (body, separator.as_ref(), *operator, rest),
            input,
            position,
            bindings,
            Vec::new(),
            next,
        ),
    }
}

fn repeat(
    (body, separator, operator, rest): (&[Matcher], Option<&TokenTree>, char, &[Matcher]),
    input: &[TokenTree],
    position: usize,
    bindings: Bindings,
    iterations: Vec<Bindings>,
    next: &mut Continuation<'_>,
) -> Option<Bindings> {
    if operator != '?' || iterations.is_empty() {
        let start = match (iterations.is_empty(), separator) {
            (false, Some(separator)) => input
                .get(position)
                .filter(|found| same(found, separator))
                .map(|_| position + 1),
            _ => Some(position),
        };
        if let Some(start) = start {
            let found = match_seq(body, input, start, Bindings::new(), &mut |end, inner| {
                if end == position {
                    return None;
                }
                let mut iterations = iterations.clone();
                iterations.push(inner);
                repeat(
                    (body, separator, operator, rest),
                    input,
                    end,
                    bindings.clone(),
                    iterations,
                    next,
                )
            });
            if found.is_some() {
                return found;
            }
        }
    }
    if operator == '+' && iterations.is_empty() {
        return None;
    }
    let mut bindings = bindings;
    let mut names = BTreeSet::new();
    matcher_names(body, &mut names);
    for name in names {
        let sequence = iterations
            .iter()
            .map(|iteration| {
                iteration
                    .get(&name)
                    .cloned()
                    .unwrap_or(Fragment::Seq(Vec::new()))
            })
            .collect();
        bindings.insert(name, Fragment::Seq(sequence));
    }
    match_seq(rest, input, position, bindings, next)
}

fn matcher_names(matchers: &[Matcher], names: &mut BTreeSet<String>) {
    for matcher in matchers {
        match matcher {
            Matcher::Fragment(name, _) => {
                names.insert(name.clone());
            }
            Matcher::Group(_, inner) | Matcher::Repeat(inner, _, _) => matcher_names(inner, names),
            Matcher::Token(_) => {}
        }
    }
}

fn lookup<'a>(fragment: &'a Fragment, indices: &[usize]) -> Option<&'a Fragment> {
    let mut current = fragment;
    for index in indices {
        match current {
            Fragment::Seq(items) => current = items.get(*index)?,
            Fragment::Leaf(_) => return Some(current),
        }
    }
    Some(current)
}

fn count(templates: &[Template], bindings: &Bindings, indices: &[usize]) -> Option<usize> {
    templates.iter().find_map(|template| match template {
        Template::Variable(name) => match lookup(bindings.get(name)?, indices)? {
            Fragment::Seq(items) => Some(items.len()),
            Fragment::Leaf(_) => None,
        },
        Template::Group(_, inner) | Template::Repeat(inner, _, _) => {
            count(inner, bindings, indices)
        }
        _ => None,
    })
}

fn transcribe(
    templates: &[Template],
    bindings: &Bindings,
    indices: &[usize],
    out: &mut Vec<TokenTree>,
) -> Option<()> {
    for template in templates {
        match template {
            Template::Token(token) => out.push(token.clone()),
            Template::Crate => out.push(TokenTree::Ident(Ident::new("crate", Span::call_site()))),
            Template::Group(delimiter, inner) => {
                let mut nested = Vec::new();
                transcribe(inner, bindings, indices, &mut nested)?;
                out.push(TokenTree::Group(Group::new(
                    *delimiter,
                    nested.into_iter().collect(),
                )));
            }
            Template::Variable(name) => match bindings.get(name) {
                Some(fragment) => match lookup(fragment, indices)? {
                    Fragment::Leaf(tokens) => out.extend(tokens.iter().cloned()),
                    Fragment::Seq(_) => return None,
                },
                None => {
                    out.push(TokenTree::Punct(Punct::new('$', Spacing::Alone)));
                    out.push(TokenTree::Ident(Ident::new(name, Span::call_site())));
                }
            },
            Template::Repeat(inner, separator, _) => {
                let total = count(inner, bindings, indices)?;
                for index in 0..total {
                    if index > 0
                        && let Some(separator) = separator
                    {
                        out.push(separator.clone());
                    }
                    let mut nested = indices.to_vec();
                    nested.push(index);
                    transcribe(inner, bindings, &nested, out)?;
                }
            }
        }
    }
    Some(())
}

pub(super) fn expand(rules: &[Rule], input: TokenStream) -> Option<TokenStream> {
    let input = trees(input);
    rules.iter().find_map(|rule| {
        let bindings = match_seq(
            &rule.matcher,
            &input,
            0,
            Bindings::new(),
            &mut |end, bindings| (end == input.len()).then_some(bindings),
        )?;
        let mut out = Vec::new();
        transcribe(&rule.template, &bindings, &[], &mut out)?;
        Some(out.into_iter().collect())
    })
}

pub(super) fn invoked(rules: &[Rule]) -> (bool, BTreeSet<String>) {
    fn walk(stream: TokenStream, declares: &mut bool, invoked: &mut BTreeSet<String>) {
        let tokens = trees(stream);
        for (index, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Ident(ident) => {
                    if ident == "struct" || ident == "enum" || ident == "union" {
                        *declares = true;
                    }
                    if punct(tokens.get(index + 1), '!') {
                        invoked.insert(ident.to_string());
                    }
                }
                TokenTree::Group(group) => walk(group.stream(), declares, invoked),
                _ => {}
            }
        }
    }
    let mut declares = false;
    let mut invoked = BTreeSet::new();
    for rule in rules {
        walk(rule.raw.clone(), &mut declares, &mut invoked);
    }
    (declares, invoked)
}
