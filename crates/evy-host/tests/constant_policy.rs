//! Source policy: no hand-assigned application constants in handwritten code (see
//! `docs/configuration.md`, "Keeping values out of code"). A narrow set of high-confidence checks
//! over every Rust source, shell script, Python script and Dockerfile in the workspace, tests
//! included. The examples in `config/fixtures/host/constant_policy.json` pin what each rule
//! catches and what it deliberately leaves alone.

use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Violation {
    line: usize,
    rule: &'static str,
    detail: String,
}

/// What the rules look for (`policy` in the fixture).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    /// Macros whose literal arguments name a resource or Cargo metadata rather than a value.
    reference_macros: Vec<String>,
    /// Constructors whose arguments are a duration.
    duration_calls: Vec<String>,
    /// Calls whose argument is a queue capacity.
    capacity_calls: Vec<String>,
    /// GPUI length and colour constructors.
    ui_calls: Vec<String>,
    /// GPUI scale-step helpers that express layout semantics rather than a size.
    ui_layout_steps: Vec<String>,
    /// GPUI scale-step helpers: a prefix, `_`, and a step such as `2`, `0p5` or `1p5`.
    ui_step_prefixes: Vec<String>,
    /// Workspace directories holding handwritten sources.
    scanned_dirs: Vec<String>,
    skipped_dirs: Vec<String>,
    /// Besides `scheme://host` and IPv4 addresses, text that names a fixed destination.
    endpoint_markers: Vec<String>,
}

fn has(list: &[String], name: &str) -> bool {
    list.iter().any(|item| item == name)
}

struct Checker<'p> {
    policy: &'p Policy,
    out: Vec<Violation>,
    /// Inside a `const` or `static` initializer.
    in_constant: bool,
}

impl Checker<'_> {
    fn push(&mut self, span: proc_macro2::Span, rule: &'static str, detail: String) {
        self.out.push(Violation {
            line: span.start().line,
            rule,
            detail,
        });
    }

    fn check_text_literal(&mut self, span: proc_macro2::Span, text: &str) {
        if looks_like_endpoint(self.policy, text) {
            self.push(span, "endpoint", format!("{text:?}"));
        }
    }

    /// Literal tokens of a macro call: endpoints everywhere, any literal inside a constant.
    fn check_tokens(&mut self, tokens: TokenStream) {
        let mut previous_ident: Option<String> = None;
        for tree in tokens {
            match tree {
                TokenTree::Group(group) => {
                    if previous_ident
                        .as_deref()
                        .is_some_and(|name| has(&self.policy.reference_macros, name))
                    {
                        previous_ident = None;
                        continue;
                    }
                    self.check_tokens(group.stream());
                }
                TokenTree::Literal(literal) => {
                    if let Ok(syn::Lit::Str(s)) = syn::parse_str::<syn::Lit>(&literal.to_string()) {
                        self.check_text_literal(literal.span(), &s.value());
                    }
                    if self.in_constant {
                        self.push(literal.span(), "named-constant", literal.to_string());
                    }
                }
                TokenTree::Ident(ident) => previous_ident = Some(ident.to_string()),
                TokenTree::Punct(_) => {}
            }
        }
    }

    fn check_constant(&mut self, expr: &syn::Expr) {
        let outer = self.in_constant;
        self.in_constant = true;
        self.visit_expr(expr);
        self.in_constant = outer;
    }
}

/// `scheme://host…`, an IPv4 address or an endpoint marker: a fixed destination.
fn looks_like_endpoint(policy: &Policy, text: &str) -> bool {
    let after_scheme = text.split("://").skip(1).any(|rest| {
        rest.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '[')
    });
    let ipv4 = text
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .any(|word| {
            let parts: Vec<&str> = word.split('.').collect();
            parts.len() == 4
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.parse::<u8>().is_ok())
        });
    after_scheme
        || ipv4
        || policy
            .endpoint_markers
            .iter()
            .any(|marker| text.contains(marker.as_str()))
}

/// A constant expression: literals combined by operators, casts, negation and parentheses.
fn is_constant(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Lit(lit) => !matches!(lit.lit, syn::Lit::Bool(_)),
        syn::Expr::Unary(u) => is_constant(&u.expr),
        syn::Expr::Binary(b) => is_constant(&b.left) && is_constant(&b.right),
        syn::Expr::Paren(p) => is_constant(&p.expr),
        syn::Expr::Cast(c) => is_constant(&c.expr),
        syn::Expr::Group(g) => is_constant(&g.expr),
        _ => false,
    }
}

fn last_segment(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

fn is_ui_step(policy: &Policy, name: &str) -> bool {
    if has(&policy.ui_layout_steps, name) {
        return false;
    }
    policy.ui_step_prefixes.iter().any(|prefix| {
        name.strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('_'))
            .is_some_and(|step| {
                step.chars().next().is_some_and(|c| c.is_ascii_digit())
                    && step.chars().all(|c| c.is_ascii_digit() || c == 'p')
            })
    })
}

impl<'ast> Visit<'ast> for Checker<'_> {
    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        // Doc comments are prose.
        if attr.path().is_ident("doc") {
            return;
        }
        if attr.path().is_ident("arg") || attr.path().is_ident("command") {
            let tokens = attr.meta.to_token_stream_string();
            if tokens.contains("default_value") {
                let mut defaulted = false;
                let _ = attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("default_value") || meta.path.is_ident("default_value_t")
                    {
                        let value: syn::Expr = meta.value()?.parse()?;
                        defaulted |= is_constant(&value);
                    } else if meta.input.peek(syn::Token![=]) {
                        let _: syn::Expr = meta.value()?.parse()?;
                    }
                    Ok(())
                });
                if defaulted {
                    self.push(attr.span(), "clap-default", tokens);
                }
            }
        }
        visit::visit_attribute(self, attr);
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        for attr in &item.attrs {
            self.visit_attribute(attr);
        }
        self.check_constant(&item.expr);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        for attr in &item.attrs {
            self.visit_attribute(attr);
        }
        self.check_constant(&item.expr);
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        self.check_constant(&item.expr);
    }

    fn visit_trait_item_const(&mut self, item: &'ast syn::TraitItemConst) {
        if let Some((_, expr)) = &item.default {
            self.check_constant(expr);
        }
    }

    /// A closure in an initializer (`LazyLock::new(|| …)`) is code that runs later, not the
    /// constant's value: its literals follow the ordinary rules, unless it just returns one.
    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        if self.in_constant && is_constant(&closure.body) {
            self.push(
                closure.span(),
                "named-constant",
                closure.to_token_stream_string(),
            );
            return;
        }
        let outer = self.in_constant;
        self.in_constant = false;
        visit::visit_expr_closure(self, closure);
        self.in_constant = outer;
    }

    fn visit_lit(&mut self, lit: &'ast syn::Lit) {
        if let syn::Lit::Str(s) = lit {
            self.check_text_literal(s.span(), &s.value());
        }
        if self.in_constant && !matches!(lit, syn::Lit::Bool(_)) {
            self.push(lit.span(), "named-constant", lit.to_token_stream_string());
        }
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let name = mac.path.segments.last().map(|s| s.ident.to_string());
        if name
            .as_deref()
            .is_some_and(|name| has(&self.policy.reference_macros, name))
        {
            return;
        }
        self.check_tokens(mac.tokens.clone());
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Some(name) = last_segment(&call.func) {
            let constant_args = !call.args.is_empty() && call.args.iter().all(is_constant);
            if constant_args {
                let p = self.policy;
                let rule = if has(&p.duration_calls, &name) {
                    Some("duration")
                } else if has(&p.capacity_calls, &name) {
                    Some("capacity")
                } else if has(&p.ui_calls, &name) {
                    Some("ui-size")
                } else {
                    None
                };
                if let Some(rule) = rule {
                    self.push(call.span(), rule, call.to_token_stream_string());
                }
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let name = call.method.to_string();
        if call.args.is_empty() && is_ui_step(self.policy, &name) {
            self.push(call.method.span(), "ui-size", format!(".{name}()"));
        }
        visit::visit_expr_method_call(self, call);
    }
}

trait TokenText {
    fn to_token_stream_string(&self) -> String;
}

impl<T: quote::ToTokens> TokenText for T {
    fn to_token_stream_string(&self) -> String {
        self.to_token_stream().to_string()
    }
}

fn check_rust(policy: &Policy, source: &str) -> Result<Vec<Violation>, String> {
    let file = syn::parse_file(source).map_err(|e| e.to_string())?;
    let mut checker = Checker {
        policy,
        out: Vec::new(),
        in_constant: false,
    };
    checker.visit_file(&file);
    Ok(checker.out)
}

fn line_rule(
    source: &str,
    comment: &str,
    rule: &'static str,
    violates: impl Fn(&str) -> bool,
) -> Vec<Violation> {
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with(comment))
        .filter(|(_, line)| violates(line))
        .map(|(i, line)| Violation {
            line: i + 1,
            rule,
            detail: line.trim().to_owned(),
        })
        .collect()
}

/// `${NAME:-literal}`: a fallback value inside an environment lookup.
fn check_shell(source: &str) -> Vec<Violation> {
    line_rule(source, "#", "shell-fallback", |line| {
        line.split("${").skip(1).any(|rest| {
            rest.split_once(":-")
                .filter(|(name, _)| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                .is_some_and(|(_, fallback)| {
                    !fallback.starts_with('$') && !fallback.starts_with('}')
                })
        })
    })
}

/// `.get(key, default)` or `getenv(key, default)`: a fallback value in a lookup.
fn check_python(source: &str) -> Vec<Violation> {
    line_rule(source, "#", "python-default", |line| {
        ["get(", "getenv("].iter().any(|call| {
            line.split(call).skip(1).any(|rest| {
                let mut depth = 0;
                for c in rest.chars() {
                    match c {
                        '(' | '[' | '{' => depth += 1,
                        ')' | ']' | '}' if depth == 0 => return false,
                        ')' | ']' | '}' => depth -= 1,
                        ',' if depth == 0 => return true,
                        _ => {}
                    }
                }
                false
            })
        })
    })
}

/// `ARG NAME=value`, `ENV NAME value` without a build argument, or `FROM image` with a literal.
fn check_dockerfile(source: &str) -> Vec<Violation> {
    line_rule(source, "#", "docker-literal", |line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["ARG", spec, ..] => spec.contains('='),
            ["ENV", rest @ ..] => {
                let value = rest.join(" ");
                let value = value
                    .split_once('=')
                    .map(|(_, v)| v.to_owned())
                    .or_else(|| rest.get(1..).map(|v| v.join(" ")))
                    .unwrap_or_default();
                !value.is_empty() && !value.contains('$')
            }
            ["FROM", image, ..] => !image.starts_with('$'),
            _ => false,
        }
    })
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../config/fixtures/host/constant_policy.json"
    ))
    .unwrap()
}

fn rules(violations: &[Violation]) -> Vec<&'static str> {
    let mut rules: Vec<_> = violations.iter().map(|v| v.rule).collect();
    rules.dedup();
    rules
}

fn policy(fixture: &serde_json::Value) -> Policy {
    serde_json::from_value(fixture["policy"].clone()).unwrap()
}

/// A checker for one language's sources.
type Check<'a> = &'a dyn Fn(&str) -> Vec<Violation>;

#[test]
fn each_rule_catches_its_examples_and_nothing_else() {
    let fixture = fixture();
    let policy = policy(&fixture);
    let rust = |s: &str| check_rust(&policy, s).expect("example parses");
    let check: [(&str, Check); 4] = [
        ("rust", &rust),
        ("shell", &check_shell),
        ("python", &check_python),
        ("dockerfile", &check_dockerfile),
    ];
    for (language, check) in check {
        for example in fixture[language].as_array().unwrap() {
            let source = example["source"].as_str().unwrap();
            let found = rules(&check(source));
            let want: Vec<&str> = example["rule"].as_str().into_iter().collect();
            assert_eq!(found, want, "{language}: {source}");
        }
    }
}

fn sources(dir: &Path, skipped: &[String], out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !has(skipped, &name) {
                sources(&path, skipped, out);
            }
        } else {
            out.push(path);
        }
    }
}

/// Every handwritten source in the workspace: Rust in the crates, shell scripts, the runtime
/// images' Dockerfiles and Python scripts. Data resources under `config/` are the destination
/// and are not checked.
#[test]
fn workspace_has_no_hardcoded_constants() {
    let fixture = fixture();
    let policy = policy(&fixture);
    let root = workspace();
    let mut files = Vec::new();
    for dir in &policy.scanned_dirs {
        sources(&root.join(dir), &policy.skipped_dirs, &mut files);
    }
    files.sort();
    let mut report = Vec::new();
    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy();
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let text = || std::fs::read_to_string(path).unwrap();
        let found = match extension {
            "rs" => match check_rust(&policy, &text()) {
                Ok(found) => found,
                Err(e) => {
                    report.push(format!("{}: cannot parse: {e}", path.display()));
                    continue;
                }
            },
            "sh" => check_shell(&text()),
            "py" => check_python(&text()),
            _ if name == "Dockerfile" => check_dockerfile(&text()),
            _ => continue,
        };
        for v in found {
            let shown = path.strip_prefix(&root).unwrap_or(path);
            report.push(format!(
                "{}:{} [{}] {}",
                shown.display(),
                v.line,
                v.rule,
                v.detail
            ));
        }
    }
    assert!(
        report.is_empty(),
        "{} hardcoded values (move each to its resource; see docs/configuration.md):\n{}",
        report.len(),
        report.join("\n")
    );
}
