use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{Delimiter, Group, Ident, Punct, Spacing, Span, TokenStream, TokenTree};
use syn::parse::{Parse, ParseStream, Parser};

const MARKER: &str = "__evidence_scan_fragment_";

const KINDS: &[&str] = &[
    "ident",
    "lifetime",
    "tt",
    "literal",
    "ty",
    "path",
    "expr",
    "meta",
    "vis",
    "block",
    "item",
    "stmt",
    "pat",
    "pat_param",
];

enum Matcher {
    Token(TokenTree),
    Group(Delimiter, Vec<Matcher>),
    Fragment(String, String),
    Repeat(Vec<Matcher>, Option<TokenTree>, char),
}

enum Template {
    Token(TokenTree),
    Group(Delimiter, Vec<Template>),
    Variable(String),
    Crate,
    Repeat(Vec<Template>, Option<TokenTree>, char),
}

#[derive(Clone)]
enum Fragment {
    Leaf(String, Vec<TokenTree>),
    Seq(Vec<Fragment>),
}

type Bindings = BTreeMap<String, Fragment>;

type Matched = Result<Option<Bindings>, String>;

type Continuation<'a> = dyn FnMut(usize, Bindings) -> Matched + 'a;

pub(super) struct Rule {
    matcher: Vec<Matcher>,
    template: Vec<Template>,
}

fn trees(stream: TokenStream) -> Vec<TokenTree> {
    stream.into_iter().collect()
}

fn punct(token: Option<&TokenTree>, expected: char) -> bool {
    matches!(token, Some(TokenTree::Punct(punct)) if punct.as_char() == expected)
}

pub(super) fn rules(body: TokenStream) -> Result<Vec<Rule>, String> {
    let tokens = trees(body);
    let mut rules = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let Some(TokenTree::Group(matcher)) = tokens.get(index) else {
            return Err("a rule does not start with a delimited matcher".to_owned());
        };
        if !punct(tokens.get(index + 1), '=') || !punct(tokens.get(index + 2), '>') {
            return Err("a rule has no `=>`".to_owned());
        }
        let Some(TokenTree::Group(template)) = tokens.get(index + 3) else {
            return Err("a rule has no delimited transcriber".to_owned());
        };
        rules.push(Rule {
            matcher: matchers(&trees(matcher.stream()))?,
            template: templates(&trees(template.stream()))?,
        });
        index += 4;
        if punct(tokens.get(index), ';') {
            index += 1;
        }
    }
    Ok(rules)
}

fn repetition(tokens: &[TokenTree], at: usize) -> Result<(Option<TokenTree>, char, usize), String> {
    let operator = |token: Option<&TokenTree>| match token {
        Some(TokenTree::Punct(punct)) if matches!(punct.as_char(), '*' | '+' | '?') => {
            Some(punct.as_char())
        }
        _ => None,
    };
    if let Some(found) = operator(tokens.get(at)) {
        return Ok((None, found, 1));
    }
    match (tokens.get(at), operator(tokens.get(at + 1))) {
        (Some(TokenTree::Punct(separator)), Some(found)) if separator.as_char() != '$' => {
            Ok((Some(tokens[at].clone()), found, 2))
        }
        (Some(TokenTree::Ident(_) | TokenTree::Literal(_)), Some(found)) => {
            Ok((Some(tokens[at].clone()), found, 2))
        }
        _ => Err("a repetition separator or operator is not supported".to_owned()),
    }
}

fn matchers(tokens: &[TokenTree]) -> Result<Vec<Matcher>, String> {
    let mut out = Vec::new();
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        match token {
            TokenTree::Punct(dollar) if dollar.as_char() == '$' => match tokens.get(index + 1) {
                Some(TokenTree::Ident(name)) if name != "crate" => {
                    let Some(TokenTree::Ident(kind)) = tokens.get(index + 3) else {
                        return Err(format!("matcher variable ${name} has no fragment kind"));
                    };
                    if !punct(tokens.get(index + 2), ':') {
                        return Err(format!("matcher variable ${name} has no fragment kind"));
                    }
                    let kind = kind.to_string();
                    if !KINDS.contains(&kind.as_str()) {
                        return Err(format!("fragment kind `{kind}` is not supported"));
                    }
                    out.push(Matcher::Fragment(name.to_string(), kind));
                    index += 4;
                }
                Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis => {
                    let body = matchers(&trees(group.stream()))?;
                    let (separator, operator, used) = repetition(tokens, index + 2)?;
                    out.push(Matcher::Repeat(body, separator, operator));
                    index += 2 + used;
                }
                _ => return Err("a matcher `$` construct is not supported".to_owned()),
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
    Ok(out)
}

fn templates(tokens: &[TokenTree]) -> Result<Vec<Template>, String> {
    let mut out = Vec::new();
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        match token {
            TokenTree::Punct(dollar) if dollar.as_char() == '$' => match tokens.get(index + 1) {
                Some(TokenTree::Ident(name)) if name == "crate" => {
                    out.push(Template::Crate);
                    index += 2;
                }
                Some(TokenTree::Ident(name)) => {
                    out.push(Template::Variable(name.to_string()));
                    index += 2;
                }
                Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis => {
                    let body = templates(&trees(group.stream()))?;
                    let (separator, operator, used) = repetition(tokens, index + 2)?;
                    out.push(Template::Repeat(body, separator, operator));
                    index += 2 + used;
                }
                _ => return Err("a transcriber `$` construct is not supported".to_owned()),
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
    Ok(out)
}

fn marker(token: &TokenTree) -> Option<String> {
    let TokenTree::Group(group) = token else {
        return None;
    };
    if group.delimiter() != Delimiter::None {
        return None;
    }
    match group.stream().into_iter().next() {
        Some(TokenTree::Ident(ident)) => ident.to_string().strip_prefix(MARKER).map(str::to_owned),
        _ => None,
    }
}

fn marked(tokens: &[TokenTree]) -> bool {
    tokens.iter().any(|token| {
        marker(token).is_some()
            || matches!(token, TokenTree::Group(group) if marked(&trees(group.stream())))
    })
}

pub(super) fn strip(stream: TokenStream) -> TokenStream {
    stream
        .into_iter()
        .map(|token| match token {
            TokenTree::Group(group) => {
                let inner = if marker(&TokenTree::Group(group.clone())).is_some() {
                    group.stream().into_iter().skip(1).collect()
                } else {
                    group.stream()
                };
                TokenTree::Group(Group::new(group.delimiter(), strip(inner)))
            }
            other => other,
        })
        .collect()
}

pub(super) fn top_level_invocations(stream: &TokenStream) -> Vec<TokenStream> {
    let tokens = trees(stream.clone());
    tokens
        .windows(3)
        .filter_map(|window| match window {
            [
                TokenTree::Ident(_),
                TokenTree::Punct(bang),
                TokenTree::Group(group),
            ] if bang.as_char() == '!' => Some(group.stream()),
            _ => None,
        })
        .collect()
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
) -> Result<Option<usize>, String> {
    let stream = strip(input.iter().cloned().collect());
    let Ok(rest) = (|stream: ParseStream<'_>| {
        parse(stream)?;
        stream.parse::<TokenStream>()
    })
    .parse2(stream) else {
        return Ok(None);
    };
    let Some(length) = input.len().checked_sub(rest.into_iter().count()) else {
        return Ok(None);
    };
    if length == 0 {
        return Ok(None);
    }
    if marked(&input[..length]) {
        return Err("a forwarded fragment inside a parsed fragment is not supported".to_owned());
    }
    Ok(Some(length))
}

fn consumed<T: Parse>(input: &[TokenTree]) -> Result<Option<usize>, String> {
    consumed_with(input, T::parse)
}

fn fragment(kind: &str, input: &[TokenTree]) -> Result<Option<usize>, String> {
    if let Some(forwarded) = input.first().and_then(marker) {
        return Ok((kind == "tt" || kind == forwarded).then_some(1));
    }
    match kind {
        "ident" => {
            Ok(matches!(input.first(), Some(TokenTree::Ident(ident)) if ident != "_").then_some(1))
        }
        "lifetime" => Ok((punct(input.first(), '\'')
            && matches!(input.get(1), Some(TokenTree::Ident(_))))
        .then_some(2)),
        "tt" => Ok(input.first().map(|_| 1)),
        "literal" => Ok(match input.first() {
            Some(TokenTree::Literal(_)) => Some(1),
            Some(TokenTree::Ident(ident)) if ident == "true" || ident == "false" => Some(1),
            Some(TokenTree::Punct(minus)) if minus.as_char() == '-' => {
                matches!(input.get(1), Some(TokenTree::Literal(_))).then_some(2)
            }
            _ => None,
        }),
        "ty" => consumed::<syn::Type>(input),
        "path" => consumed::<syn::Path>(input),
        "expr" => consumed::<syn::Expr>(input),
        "meta" => consumed::<syn::Meta>(input),
        "vis" => match consumed::<syn::Visibility>(input)? {
            Some(length) => Ok(Some(length)),
            None => Ok(Some(0)),
        },
        "block" => consumed::<syn::Block>(input),
        "item" => consumed::<syn::Item>(input),
        "stmt" => consumed::<syn::Stmt>(input),
        "pat" => consumed_with(input, syn::Pat::parse_multi_with_leading_vert),
        "pat_param" => consumed_with(input, syn::Pat::parse_single),
        other => Err(format!("fragment kind `{other}` is not supported")),
    }
}

fn match_seq(
    matchers: &[Matcher],
    input: &[TokenTree],
    position: usize,
    bindings: Bindings,
    next: &mut Continuation<'_>,
) -> Matched {
    let Some((first, rest)) = matchers.split_first() else {
        return next(position, bindings);
    };
    match first {
        Matcher::Token(token) => match input.get(position) {
            Some(found) if same(found, token) => {
                match_seq(rest, input, position + 1, bindings, next)
            }
            _ => Ok(None),
        },
        Matcher::Group(delimiter, inner) => {
            let Some(TokenTree::Group(group)) = input.get(position) else {
                return Ok(None);
            };
            if group.delimiter() != *delimiter {
                return Ok(None);
            }
            let contents = trees(group.stream());
            let Some(bindings) = match_seq(inner, &contents, 0, bindings, &mut |end, bindings| {
                Ok((end == contents.len()).then_some(bindings))
            })?
            else {
                return Ok(None);
            };
            match_seq(rest, input, position + 1, bindings, next)
        }
        Matcher::Fragment(name, kind) => {
            let Some(length) = fragment(kind, input.get(position..).unwrap_or_default())? else {
                return Ok(None);
            };
            let mut bindings = bindings;
            bindings.insert(
                name.clone(),
                Fragment::Leaf(kind.clone(), input[position..position + length].to_vec()),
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
    mut iterations: Vec<Bindings>,
    next: &mut Continuation<'_>,
) -> Matched {
    if operator != '?' || iterations.is_empty() {
        let start = match (iterations.is_empty(), separator) {
            (false, Some(separator)) => input
                .get(position)
                .filter(|found| same(found, separator))
                .map(|_| position + 1),
            _ => Some(position),
        };
        if let Some(start) = start {
            let mut finished = None;
            let inner = match_seq(body, input, start, Bindings::new(), &mut |end, inner| {
                if end == position {
                    return Ok(None);
                }
                finished = Some(end);
                Ok(Some(inner))
            })?;
            if let (Some(inner), Some(end)) = (inner, finished) {
                iterations.push(inner);
                return repeat(
                    (body, separator, operator, rest),
                    input,
                    end,
                    bindings,
                    iterations,
                    next,
                );
            }
        }
    }
    if operator == '+' && iterations.is_empty() {
        return Ok(None);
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
            Fragment::Leaf(..) => return Some(current),
        }
    }
    Some(current)
}

fn count(templates: &[Template], bindings: &Bindings, indices: &[usize]) -> Option<usize> {
    templates.iter().find_map(|template| match template {
        Template::Variable(name) => match lookup(bindings.get(name)?, indices)? {
            Fragment::Seq(items) => Some(items.len()),
            Fragment::Leaf(..) => None,
        },
        Template::Group(_, inner) | Template::Repeat(inner, _, _) => {
            count(inner, bindings, indices)
        }
        _ => None,
    })
}

fn emit(kind: &str, tokens: &[TokenTree], out: &mut Vec<TokenTree>) {
    let forwarded = matches!(tokens, [single] if marker(single).is_some());
    if forwarded || matches!(kind, "ident" | "lifetime" | "tt") {
        out.extend(tokens.iter().cloned());
        return;
    }
    let mut inner = vec![TokenTree::Ident(Ident::new(
        &format!("{MARKER}{kind}"),
        Span::call_site(),
    ))];
    inner.extend(tokens.iter().cloned());
    out.push(TokenTree::Group(Group::new(
        Delimiter::None,
        inner.into_iter().collect(),
    )));
}

fn transcribe(
    templates: &[Template],
    bindings: &Bindings,
    indices: &[usize],
    out: &mut Vec<TokenTree>,
) -> Result<(), String> {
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
                Some(fragment) => match lookup(fragment, indices) {
                    Some(Fragment::Leaf(kind, tokens)) => emit(kind, tokens, out),
                    _ => return Err(format!("variable ${name} is used at the wrong depth")),
                },
                None => {
                    out.push(TokenTree::Punct(Punct::new('$', Spacing::Alone)));
                    out.push(TokenTree::Ident(Ident::new(name, Span::call_site())));
                }
            },
            Template::Repeat(inner, separator, _) => {
                let total = count(inner, bindings, indices)
                    .ok_or_else(|| "a transcriber repetition has no variable".to_owned())?;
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
    Ok(())
}

pub(super) fn expand(rules: &[Rule], input: TokenStream) -> Result<TokenStream, String> {
    let input = trees(input);
    for rule in rules {
        let matched = match_seq(
            &rule.matcher,
            &input,
            0,
            Bindings::new(),
            &mut |end, bindings| Ok((end == input.len()).then_some(bindings)),
        )?;
        if let Some(bindings) = matched {
            let mut out = Vec::new();
            transcribe(&rule.template, &bindings, &[], &mut out)?;
            return Ok(out.into_iter().collect());
        }
    }
    Err("no macro rule matches".to_owned())
}
