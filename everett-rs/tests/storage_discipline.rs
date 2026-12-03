//! Private files must go through `storage::save`. Replacing a file with `fs::rename`
//! or `fs::copy` creates it under the caller's umask, which made inbox compaction
//! (#236), live records (#246) and a Codex config rewrite (#260) world-readable.
//!
//! Each non-test source file may use these calls no more often than the baseline.
//! New uses fail; removing one fails until the baseline is lowered, so it only shrinks.

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use syn::visit::{self, Visit};

const BASELINE: &str = "tests/storage_discipline.baseline";

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Count production calls while dropping `#[cfg(test)]`-gated Rust nodes.
/// Parsed item boundaries handle generics, return types, inline variants, and
/// literals; macro token trees are scanned opaquely so macro metavariables are
/// never mistaken for attributed production items.
fn production_count(text: &str) -> usize {
    let file = syn::parse_file(text).expect("source must parse as Rust");
    if cfg_test(&file.attrs) {
        return 0;
    }
    let mut counter = CallCounter::default();
    counter.visit_file(&file);
    counter.count
}

fn cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let cfg = attr.path().segments.len() == 1
            && attr
                .path()
                .segments
                .last()
                .is_some_and(|segment| ident_matches(&segment.ident.to_string(), "cfg"));
        let test = attr
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|idents| idents.len() == 1 && ident_matches(&idents[0].to_string(), "test"));
        cfg && test
    })
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn trait_item_attrs(item: &syn::TraitItem) -> &[syn::Attribute] {
    match item {
        syn::TraitItem::Const(item) => &item.attrs,
        syn::TraitItem::Fn(item) => &item.attrs,
        syn::TraitItem::Type(item) => &item.attrs,
        syn::TraitItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn impl_item_attrs(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(item) => &item.attrs,
        syn::ImplItem::Fn(item) => &item.attrs,
        syn::ImplItem::Type(item) => &item.attrs,
        syn::ImplItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn expr_attrs(expr: &syn::Expr) -> &[syn::Attribute] {
    match expr {
        syn::Expr::Array(syn::ExprArray { attrs, .. })
        | syn::Expr::Assign(syn::ExprAssign { attrs, .. })
        | syn::Expr::Async(syn::ExprAsync { attrs, .. })
        | syn::Expr::Await(syn::ExprAwait { attrs, .. })
        | syn::Expr::Binary(syn::ExprBinary { attrs, .. })
        | syn::Expr::Block(syn::ExprBlock { attrs, .. })
        | syn::Expr::Break(syn::ExprBreak { attrs, .. })
        | syn::Expr::Call(syn::ExprCall { attrs, .. })
        | syn::Expr::Cast(syn::ExprCast { attrs, .. })
        | syn::Expr::Closure(syn::ExprClosure { attrs, .. })
        | syn::Expr::Const(syn::ExprConst { attrs, .. })
        | syn::Expr::Continue(syn::ExprContinue { attrs, .. })
        | syn::Expr::Field(syn::ExprField { attrs, .. })
        | syn::Expr::ForLoop(syn::ExprForLoop { attrs, .. })
        | syn::Expr::Group(syn::ExprGroup { attrs, .. })
        | syn::Expr::If(syn::ExprIf { attrs, .. })
        | syn::Expr::Index(syn::ExprIndex { attrs, .. })
        | syn::Expr::Infer(syn::ExprInfer { attrs, .. })
        | syn::Expr::Let(syn::ExprLet { attrs, .. })
        | syn::Expr::Lit(syn::ExprLit { attrs, .. })
        | syn::Expr::Loop(syn::ExprLoop { attrs, .. })
        | syn::Expr::Macro(syn::ExprMacro { attrs, .. })
        | syn::Expr::Match(syn::ExprMatch { attrs, .. })
        | syn::Expr::MethodCall(syn::ExprMethodCall { attrs, .. })
        | syn::Expr::Paren(syn::ExprParen { attrs, .. })
        | syn::Expr::Path(syn::ExprPath { attrs, .. })
        | syn::Expr::Range(syn::ExprRange { attrs, .. })
        | syn::Expr::RawAddr(syn::ExprRawAddr { attrs, .. })
        | syn::Expr::Reference(syn::ExprReference { attrs, .. })
        | syn::Expr::Repeat(syn::ExprRepeat { attrs, .. })
        | syn::Expr::Return(syn::ExprReturn { attrs, .. })
        | syn::Expr::Struct(syn::ExprStruct { attrs, .. })
        | syn::Expr::Try(syn::ExprTry { attrs, .. })
        | syn::Expr::TryBlock(syn::ExprTryBlock { attrs, .. })
        | syn::Expr::Tuple(syn::ExprTuple { attrs, .. })
        | syn::Expr::Unary(syn::ExprUnary { attrs, .. })
        | syn::Expr::Unsafe(syn::ExprUnsafe { attrs, .. })
        | syn::Expr::While(syn::ExprWhile { attrs, .. })
        | syn::Expr::Yield(syn::ExprYield { attrs, .. }) => attrs,
        _ => &[],
    }
}

fn ident_matches(text: &str, expected: &str) -> bool {
    text.strip_prefix("r#").unwrap_or(text) == expected
}

#[derive(Default)]
struct CallCounter {
    count: usize,
}

impl<'ast> Visit<'ast> for CallCounter {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if !cfg_test(item_attrs(item)) {
            visit::visit_item(self, item);
        }
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        if !cfg_test(&variant.attrs) {
            visit::visit_variant(self, variant);
        }
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if !cfg_test(&field.attrs) {
            visit::visit_field(self, field);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if !cfg_test(trait_item_attrs(item)) {
            visit::visit_trait_item(self, item);
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if !cfg_test(impl_item_attrs(item)) {
            visit::visit_impl_item(self, item);
        }
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        if !cfg_test(expr_attrs(expr)) {
            visit::visit_expr(self, expr);
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if !cfg_test(&arm.attrs) {
            visit::visit_arm(self, arm);
        }
    }

    fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
        if !cfg_test(&field.attrs) {
            visit::visit_field_value(self, field);
        }
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        let skip = match stmt {
            syn::Stmt::Local(local) => cfg_test(&local.attrs),
            syn::Stmt::Macro(mac) => cfg_test(&mac.attrs),
            syn::Stmt::Expr(expr, _) => cfg_test(expr_attrs(expr)),
            syn::Stmt::Item(_) => false,
        };
        if !skip {
            visit::visit_stmt(self, stmt);
        }
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = call.func.as_ref() {
            let segments: Vec<&syn::Ident> = path
                .path
                .segments
                .iter()
                .map(|segment| &segment.ident)
                .collect();
            if segments.len() >= 2 {
                let name = segments[segments.len() - 1].to_string();
                let namespace = segments[segments.len() - 2].to_string();
                if ident_matches(&namespace, "fs")
                    && (ident_matches(&name, "rename") || ident_matches(&name, "copy"))
                {
                    self.count += 1;
                }
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_token_stream(&mut self, tokens: &'ast TokenStream) {
        self.count += count_macro_token_calls(tokens);
    }
}

fn count_macro_token_calls(stream: &TokenStream) -> usize {
    let tokens: Vec<TokenTree> = stream.clone().into_iter().collect();
    let mut count = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        if let TokenTree::Group(group) = token {
            count += count_macro_token_calls(&group.stream());
        }
        if index + 4 >= tokens.len() {
            continue;
        }
        let fs =
            matches!(token, TokenTree::Ident(ident) if ident_matches(&ident.to_string(), "fs"));
        let colons = matches!(&tokens[index + 1], TokenTree::Punct(p) if p.as_char() == ':')
            && matches!(&tokens[index + 2], TokenTree::Punct(p) if p.as_char() == ':');
        let call = matches!(&tokens[index + 3], TokenTree::Ident(ident) if ident_matches(&ident.to_string(), "rename") || ident_matches(&ident.to_string(), "copy"));
        let args = matches!(&tokens[index + 4], TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis);
        if fs && colons && call && args {
            count += 1;
        }
    }
    count
}

fn is_test_file(name: &str) -> bool {
    name == "tests.rs"
        || [
            "_tests.rs",
            "_model.rs",
            "_concurrency.rs",
            "_regressions.rs",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

fn production_counts() -> BTreeMap<String, usize> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    let mut counts = BTreeMap::new();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().to_string();
        if is_test_file(&name) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        let count = production_count(&text);
        if count > 0 {
            counts.insert(
                file.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .to_string(),
                count,
            );
        }
    }
    counts
}

fn baseline() -> BTreeMap<String, usize> {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(BASELINE)).unwrap();
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(path, count)| (path.to_string(), count.parse().unwrap()))
        .collect()
}

#[test]
fn macro_metavariable_attribute_does_not_hide_generated_production() {
    let text = concat!(
        "macro_rules! generated {\n",
        "    ($test:item) => {\n",
        "        #[cfg(test)]\n",
        "        $test\n",
        "        fn write(path: &Path) {\n",
        "            fs::copy(path, path).unwrap();\n",
        "        }\n",
        "    }\n",
        "}\n",
        "generated!(fn helper() {});\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn generic_test_function_is_fully_skipped() {
    let text = concat!(
        "#[cfg(test)]\n",
        "fn helper<T, U>() -> [u8; 1] {\n",
        "    fs::copy(\"a\", \"b\").unwrap();\n",
        "    [0]\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::rename(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn const_generic_return_type_is_fully_skipped() {
    let text = concat!(
        "trait X<const N: usize> {}\n",
        "#[cfg(test)]\n",
        "fn helper() -> impl X<{ 1 }> {\n",
        "    fs::copy(\"a\", \"b\").unwrap();\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::rename(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn raw_fs_identifier_counts_in_rust_and_macro_bodies() {
    let rust = "fn write(path: &Path) { std::r#fs::copy(path, path).unwrap(); }\n";
    assert_eq!(1, production_count(rust));
    let mac = concat!(
        "macro_rules! generated { () => { fn write(path: &Path) {\n",
        "    std::r#fs::copy(path, path).unwrap();\n",
        "} } }\n",
    );
    assert_eq!(1, production_count(mac));
}

#[test]
fn cfg_test_statements_are_skipped() {
    let local = concat!(
        "fn write() {\n",
        "    #[cfg(test)]\n",
        "    let x = { fs::copy(\"a\", \"b\").unwrap(); };\n",
        "}\n",
    );
    assert_eq!(0, production_count(local));
    let expression = concat!(
        "fn write() {\n",
        "    #[cfg(test)]\n",
        "    fs::copy(\"a\", \"b\").unwrap();\n",
        "}\n",
    );
    assert_eq!(0, production_count(expression));
    let mac = concat!(
        "fn write() {\n",
        "    #[cfg(test)]\n",
        "    write_private!(fs::copy(\"a\", \"b\"));\n",
        "}\n",
    );
    assert_eq!(0, production_count(mac));
    let ungated = "fn write() { write_private!(fs::copy(\"a\", \"b\")); }\n";
    assert_eq!(1, production_count(ungated));
}

#[test]
fn cfg_test_match_arm_and_array_element_are_skipped() {
    let arm = concat!(
        "fn write(x: bool) {\n",
        "    match x {\n",
        "        #[cfg(test)]\n",
        "        _ => {\n",
        "            fs::copy(\"a\", \"b\").unwrap();\n",
        "        }\n",
        "    }\n",
        "}\n",
    );
    assert_eq!(0, production_count(arm));
    let element = concat!(
        "fn write() {\n",
        "    let xs = [\n",
        "        #[cfg(test)]\n",
        "        {\n",
        "            fs::copy(\"a\", \"b\").unwrap();\n",
        "        },\n",
        "    ];\n",
        "}\n",
    );
    assert_eq!(0, production_count(element));
}

#[test]
fn raw_and_trailing_comma_cfg_test_gates_are_skipped() {
    for attr in ["#[cfg(test,)]", "#[r#cfg(r#test)]"] {
        let text =
            format!("{attr}\nmod tests {{ fn write() {{ fs::copy(\"a\", \"b\").unwrap(); }} }}\n");
        assert_eq!(0, production_count(&text));
    }
}

#[test]
fn qualified_cfg_does_not_hide_production_code() {
    let text = "#[clippy::cfg(test)]\nfn write() { fs::copy(\"a\", \"b\").unwrap(); }\n";
    assert_eq!(1, production_count(text));
}

#[test]
fn cfg_test_struct_field_is_skipped() {
    let text = concat!(
        "struct S { x: bool }\n",
        "fn write() {\n",
        "    let _s = S {\n",
        "        #[cfg(test)]\n",
        "        x: {\n",
        "            fs::copy(\"a\", \"b\").unwrap();\n",
        "            true\n",
        "        },\n",
        "    };\n",
        "}\n",
    );
    assert_eq!(0, production_count(text));
}

#[test]
fn file_level_cfg_test_is_skipped() {
    let text = "#![cfg(test)]\nfn write() { fs::copy(\"a\", \"b\").unwrap(); }\n";
    assert_eq!(0, production_count(text));
}

#[test]
fn clap_attribute_default_counts_as_a_call() {
    let text = concat!(
        "#[derive(clap::Parser)]\n",
        "struct Args {\n",
        "    #[arg(default_value_t = fs::copy(\"a\", \"b\").unwrap())]\n",
        "    count: u64,\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn string_literals_are_not_counted_as_calls() {
    let text = "fn write() { let text = \"fs::copy(\"; }\n";
    assert_eq!(0, production_count(text));
}

#[test]
fn inline_test_enum_variant_does_not_skip_the_next_function() {
    let text = concat!(
        "enum Choice {\n",
        "    #[cfg(test)]\n",
        "    Test,\n",
        "    Production,\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn raw_c_string_does_not_change_item_depth() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn c_string() { let c = cr##\"embedded \" quote { \"##; }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn array_return_type_does_not_end_test_function_skip() {
    let text = concat!(
        "#[cfg(test)]\n",
        "fn helper() -> [u8; 1] {\n",
        "    fs::copy(\"a\", \"b\").unwrap();\n",
        "    [0]\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::rename(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn string_literal_suffix_does_not_start_raw_string() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn suffix() { m!(\"first\"r\"escaped\\\"}\"); }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::rename(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn escaped_backslash_character_does_not_overmask() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn chars() { let c = '\\\\'; }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn multibyte_character_array_does_not_expose_following_quote() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn chars() { let xs = ['é', '\"']; }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn same_line_test_item_end_resumes_production_scanning() {
    let text = concat!(
        "/* comment */ #[cfg(test)] mod tests { fn x() {} } fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn raw_identifier_before_macro_string_does_not_start_raw_string() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn raw() { m!(r#r\"escaped\\\"}\"); }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::rename(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn literals_and_comments_do_not_change_item_depth() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn literals() {\n",
        "        let a = \"{\"; let b = r#\"{\"#; let c = '{'; let d = b\"{\"; let e = '\\u{7b}';\n",
        "        // {\n",
        "        /* { */\n",
        "    }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, production_count(text));
}

#[test]
fn brace_literal_inside_test_module_does_not_swallow_production_code() {
    let text = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn literal() {\n        let brace = \"{\";\n    }\n}\nfn write(path: &Path) {\n    fs::copy(path, path).unwrap();\n}\n";
    assert_eq!(1, production_count(text));
}

#[test]
fn test_item_on_the_attribute_line_does_not_swallow_the_next_item() {
    let text = "#[cfg(test)] mod tests;\nfn write(path: &Path) {\n    fs::rename(path, path).unwrap();\n}\n";
    assert_eq!(1, production_count(text));
}

#[test]
fn test_module_block_still_hides_its_calls() {
    let text = "#[cfg(test)]\nmod tests {\n    fn write() {\n        fs::rename(\"a\", \"b\").unwrap();\n    }\n}\n";
    assert_eq!(0, production_count(text));
}

#[test]
fn replacing_files_stays_within_the_baseline() {
    let allowed = baseline();
    let found = production_counts();
    let mut problems = Vec::new();
    for (file, count) in &found {
        let limit = allowed.get(file).copied().unwrap_or(0);
        if *count > limit {
            problems.push(format!(
                "{file}: {count} fs::rename/fs::copy calls, baseline {limit}. Write private files with \
                 crate::storage::save(path, bytes) (0600 temp file, fsync, atomic persist) instead of creating \
                 them under the umask."
            ));
        }
    }
    for (file, limit) in &allowed {
        let count = found.get(file).copied().unwrap_or(0);
        if count < *limit {
            problems.push(format!(
                "{file}: now {count}, baseline {limit}. Lower the line in {BASELINE}."
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}
