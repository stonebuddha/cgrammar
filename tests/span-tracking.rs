//! Source-span tracking across `#line` markers: every span — lexer tokens,
//! parser-built AST nodes, and parse errors — must resolve to the file and
//! original line active at its start, not to whichever marker came last.

use cgrammar::{span::*, *};

/// Parse a preprocessed translation unit, returning the AST and the context map.
fn parse(src: &str) -> (TranslationUnit, ContextMapping<'_>) {
    let (tokens, ctx) = lex(src, Some("main.c"));
    let result = translation_unit().parse(tokens.as_input());
    assert!(
        !result.has_errors(),
        "parse errors: {:?}",
        result.errors().collect::<Vec<_>>()
    );
    (result.into_output().unwrap(), ctx)
}

/// Resolve a span to `(filename, original 1-based line, source text at start)`,
/// asserting that the span's own `ctx_id` agrees with resolving its start offset.
fn locate<'s>(src: &'s str, ctx: &ContextMapping, span: Span) -> (String, i32, &'s str) {
    let (by_id, range) = span.at_context(ctx);
    let by_offset = ctx.context_at_offset(range.start);
    assert_eq!(by_id, by_offset, "span ctx_id disagrees with its start offset");
    let context = by_id.expect("span has a context");
    let preprocessed_line = src[..range.start].matches('\n').count() as i32 + 1;
    (
        context.filename.clone(),
        preprocessed_line - context.line_offset,
        &src[range.start..],
    )
}

fn function<'t>(tu: &'t TranslationUnit, name: &str) -> &'t FunctionDefinition {
    tu.external_declarations
        .iter()
        .find_map(|ed| match ed {
            ExternalDeclaration::Function(f) if f.declarator.value.identifier().is_some_and(|id| &*id.0 == name) => {
                Some(f)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no function {name}"))
}

/// The expression of each expression / `return` statement in the body, in order.
/// (Block items carry no span of their own; their expressions do.)
fn body_expressions(f: &FunctionDefinition) -> Vec<&Expression> {
    f.body
        .items
        .iter()
        .filter_map(|item| match item {
            BlockItem::Statement(UnlabeledStatement::Expression(ExpressionStatement { expression, .. })) => {
                expression.as_deref()
            }
            BlockItem::Statement(UnlabeledStatement::Jump { statement: JumpStatement::Return(e), .. }) => e.as_deref(),
            _ => None,
        })
        .collect()
}

/// Spans built by the parser used to carry the context of the *last* marker
/// in the input, so everything before it was attributed to the wrong file.
#[test]
fn parser_spans_resolve_to_the_marker_active_at_their_start() {
    let src = "\
# 10 \"a.c\"
int f(void)
{
  return 0;
}
# 100 \"b.h\"
int g(void) { return 1; }
";
    let (tu, ctx) = parse(src);

    let f = function(&tu, "f");
    let (file, line, text) = locate(src, &ctx, f.declarator.span);
    assert_eq!((file.as_str(), line), ("a.c", 10));
    assert!(text.starts_with("f(void)"));

    let (file, line, text) = locate(src, &ctx, f.body.span);
    assert_eq!((file.as_str(), line), ("a.c", 11));
    assert!(text.starts_with('{'));

    let (file, line, text) = locate(src, &ctx, body_expressions(f)[0].span);
    assert_eq!((file.as_str(), line), ("a.c", 12));
    assert!(text.starts_with("0;"));

    let g = function(&tu, "g");
    let (file, line, _) = locate(src, &ctx, g.body.span);
    assert_eq!((file.as_str(), line), ("b.h", 100));
}

/// Compilers replace long runs of blank lines with a marker, so markers occur
/// inside function bodies. A `{ … }` token used to take the context active at
/// its closing brace.
#[test]
fn marker_inside_a_block_does_not_move_the_block() {
    let src = "\
# 1 \"a.c\"
int f(int x)
{
  x = 1;
# 40 \"a.c\"
  return x;
}
";
    let (tu, ctx) = parse(src);
    let f = function(&tu, "f");

    let (file, line, text) = locate(src, &ctx, f.body.span);
    assert_eq!((file.as_str(), line), ("a.c", 2));
    assert!(text.starts_with('{'));

    let exprs = body_expressions(f);
    let (_, line, text) = locate(src, &ctx, exprs[0].span);
    assert_eq!(line, 3);
    assert!(text.starts_with("x = 1"));
    let (_, line, text) = locate(src, &ctx, exprs[1].span);
    assert_eq!(line, 40);
    assert!(text.starts_with("x;"));

    // The span's end lies after the marker: resolve it by offset, not ctx_id.
    let end = f.body.span.end_point().at_context(&ctx).1.start;
    assert_eq!(src[..end].chars().last(), Some('}'));
    let end_ctx = ctx.context_at_offset(end).unwrap();
    assert_eq!(src[..end].matches('\n').count() as i32 + 1 - end_ctx.line_offset, 41);
}

/// Lexer-level: a bracketed group and a concatenated string literal both span
/// a marker; each token belongs to the context at its first character.
#[test]
fn token_spans_take_the_context_at_their_start() {
    let src = "\
# 5 \"x.h\"
int a[] = { 1,
# 9 \"y.h\"
  2 };
const char *s = \"p\"
# 20 \"z.h\"
  \"q\";
";
    let (tokens, ctx) = lex(src, Some("main.c"));
    let find = |needle: &str| {
        let at = src.find(needle).unwrap();
        tokens
            .tokens
            .iter()
            .find(|t| t.span.at_context(&ctx).1.start == at)
            .unwrap()
    };
    // `{ 1, … 2 }` crosses the y.h marker; `"p" … "q"` (one token) crosses z.h.
    for (needle, file) in [("int a", "x.h"), ("{ 1", "x.h"), ("const", "y.h"), ("\"p\"", "y.h")] {
        let (context, _) = find(needle).span.at_context(&ctx);
        assert_eq!(context.unwrap().filename, file, "token {needle:?}");
    }
}

#[cfg(feature = "report")]
mod report {
    use super::*;

    /// Render all parse errors as plain text (ANSI colours stripped).
    fn render(src: &str) -> String {
        let (tokens, mut ctx) = lex(src, Some("main.c"));
        let result = translation_unit().parse(tokens.as_input());
        let errors = result.into_errors();
        assert!(!errors.is_empty(), "expected a parse error");
        let mut out = Vec::new();
        for e in errors {
            cgrammar::report(e).write(&mut ctx, &mut out).unwrap();
        }
        strip_ansi(&String::from_utf8(out).unwrap())
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// Whether `out` shows source line `line` in the margin with `text` on it.
    fn shows_line(out: &str, line: i32, text: &str) -> bool {
        out.lines().any(|l| {
            l.trim_start()
                .strip_prefix(&format!("{line} │ "))
                .is_some_and(|rest| rest.trim() == text)
        })
    }

    /// Reports name the original file and line — in the header and in the
    /// margin — for every label, here with a marker whose line number exceeds
    /// its preprocessed line.
    #[test]
    fn report_locations_use_original_file_and_line() {
        let src = "\
# 10 \"a.c\"
int f(void)
{
  return 0 +;
}
# 100 \"b.h\"
int g;
";
        let out = render(src);
        assert!(out.contains("[ a.c:12:3 ]"), "error location:\n{out}");
        assert!(shows_line(&out, 12, "return 0 +;"), "error line:\n{out}");
        assert!(shows_line(&out, 11, "{"), "compound statement label:\n{out}");
        assert!(shows_line(&out, 10, "int f(void)"), "function definition label:\n{out}");
        assert!(!out.contains("b.h"), "nothing here is in b.h:\n{out}");
    }

    /// Markers whose line number is *smaller* than the preprocessed line — the
    /// usual case after an `#include`.
    #[test]
    fn report_lines_shift_down_after_long_prefix() {
        let src = "\
# 1 \"inc.h\"
int a;
int b;
int c;
# 3 \"main.c\"
int x = ;
";
        let out = render(src);
        assert!(out.contains("[ main.c:3:7 ]"), "{out}");
        assert!(shows_line(&out, 3, "int x = ;"), "{out}");
    }

    /// `# 1 "file"` — the most common marker — leaves no room for a line break
    /// before the context; lines after the first must still be numbered right.
    #[test]
    fn report_lines_after_a_line_one_marker() {
        let src = "\
# 1 \"main.c\"
int a;
int x = ;
";
        let out = render(src);
        assert!(out.contains("[ main.c:2:7 ]"), "{out}");
        assert!(shows_line(&out, 2, "int x = ;"), "{out}");
    }

    /// Span offsets are bytes; ariadne must not read them as char offsets.
    #[test]
    fn report_columns_count_bytes_correctly_after_non_ascii() {
        let src = "const char *s = \"中文\"; int x = ;\n";
        let out = render(src);
        // The error is at `=`, the 29th character (but the 33rd byte).
        assert!(out.contains("[ main.c:1:29 ]"), "{out}");
    }
}
