//! Span utilities.

#[cfg(feature = "report")]
use std::collections::HashMap;
use std::ops::Range;

#[cfg(feature = "report")]
use ariadne::Source;
use chumsky::input::{BorrowInput, ExactSizeInput, Input, ValueInput};
#[cfg(feature = "dbg-pls")]
use dbg_pls::DebugPls;

use crate::{BalancedToken, BalancedTokenSequence, utils::Slab};

/// Source context information for error reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "dbg-pls", derive(DebugPls))]
pub struct SourceContext {
    /// The original filename.
    pub filename: String,
    /// The offset from the line numbers in the input code to the original
    /// source file.
    pub line_offset: i32,
    /// Byte offset in the (preprocessed) source where this context begins —
    /// i.e. just after the `#line` directive that introduced it. Lets a caller
    /// resolve the correct context for an arbitrary offset, independent of the
    /// `ctx_id` a span happens to carry.
    pub start_offset: usize,
}

/// An identifier for a source context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "dbg-pls", derive(DebugPls))]
pub struct ContextId(i32);

impl From<usize> for ContextId {
    fn from(value: usize) -> Self {
        ContextId(value.try_into().expect("Context ID overflow"))
    }
}

impl ContextId {
    /// A sentinel value representing no context.
    pub const fn none() -> Self {
        ContextId(-1)
    }

    /// Get the index of this context ID, if it is valid.
    pub fn idx(self) -> Option<usize> {
        if self.0 < 0 { None } else { Some(self.0 as usize) }
    }
}

/// A collection of span contexts for tracking source file information.
#[derive(Clone)]
pub struct ContextMapping<'a> {
    /// The original source code.
    pub source: &'a str,
    contexts: Slab<SourceContext>,
    #[cfg(feature = "report")]
    ctx_source: HashMap<ContextId, Source<String>>,
}

impl<'a> ContextMapping<'a> {
    /// Creates a new empty span context collection.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            contexts: Slab::new(),
            #[cfg(feature = "report")]
            ctx_source: HashMap::new(),
        }
    }

    /// Inserts a new source context and returns its ID.
    pub fn insert_context(&mut self, context: SourceContext) -> ContextId {
        self.contexts.insert(context).into()
    }

    /// The source context active at `offset` — the one with the greatest
    /// `start_offset` not exceeding `offset`. Agrees with the `ctx_id` of any
    /// span (token- or parser-built) that starts at `offset`; use it for offsets
    /// that don't come from a span's start, such as [`Span::end_point`].
    pub fn context_at_offset(&self, offset: usize) -> Option<&SourceContext> {
        self.contexts
            .iter()
            .filter(|c| c.start_offset <= offset)
            .max_by_key(|c| c.start_offset)
    }
}

#[cfg(feature = "report")]
impl<'a> ariadne::Cache<ContextId> for ContextMapping<'a> {
    type Storage = String;

    /// Every context views the whole (preprocessed) source — span offsets index
    /// into it — but numbers its lines as the original file does, so reports
    /// show `file.c:<original line>` rather than the preprocessed line.
    fn fetch(&mut self, id: &ContextId) -> Result<&Source<String>, impl std::fmt::Debug> {
        let context = id.idx().and_then(|idx| self.contexts.get(idx));
        let source = self
            .ctx_source
            .entry(*id)
            .or_insert_with(|| original_line_numbered_source(self.source, context));
        Ok::<_, ()>(source)
    }

    fn display<'b>(&self, id: &'b ContextId) -> Option<impl std::fmt::Display + 'b> {
        id.idx()
            .and_then(|idx| self.contexts.get(idx))
            .map(|ctx| ctx.filename.to_string())
    }
}

/// Build an ariadne [`Source`] over `source` whose lines, from
/// `context.start_offset` on, are numbered as in the original file.
///
/// Span offsets index the whole preprocessed text, so the text must keep its
/// byte length. ariadne numbers lines by counting line breaks — and in 0.6 its
/// margin ignores `display_line_offset` — so the bytes before the context start,
/// which this context's spans never point into, are rewritten as spaces followed
/// by exactly `first_line - 1` line breaks.
///
/// Two cases cannot be exact: a context starting at original line 1 after a
/// marker (no break may precede it, so its first line also shows the blanked
/// prefix, shifting columns on that one line); and a line number larger than the
/// prefix's byte length (only the header is then corrected, via
/// `display_line_offset`).
#[cfg(feature = "report")]
fn original_line_numbered_source(source: &str, context: Option<&SourceContext>) -> Source<String> {
    let Some(context) = context else {
        return Source::from(source.to_string());
    };
    // A context begins just after a line break, so this is a char boundary.
    let start = context.start_offset.min(source.len());
    let preprocessed_first_line = source[..start].matches('\n').count() as i32 + 1;
    let first_line = (preprocessed_first_line - context.line_offset).max(1) as usize;
    let breaks = (first_line - 1).min(start);
    let mut text = String::with_capacity(source.len());
    text.extend(std::iter::repeat_n(' ', start - breaks));
    text.extend(std::iter::repeat_n('\n', breaks));
    text.push_str(&source[start..]);
    Source::from(text).with_display_line_offset(first_line - 1 - breaks)
}

/// A source span: a byte range in the (preprocessed) source, plus the
/// source context (`#line` region) active at its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "dbg-pls", derive(DebugPls))]
pub struct Span {
    start: usize,
    len: u32,
    ctx_id: ContextId,
}

impl Default for Span {
    fn default() -> Self {
        Self {
            start: 0,
            len: 0,
            ctx_id: ContextId::none(),
        }
    }
}

impl Span {
    /// Create a new span from a range and context ID.
    pub fn new(range: std::ops::Range<usize>, ctx_id: ContextId) -> Self {
        Self {
            start: range.start,
            len: range.len().try_into().expect("Span length overflow"),
            ctx_id,
        }
    }

    /// Create a new end-of-input span at the given position and context ID.
    pub fn new_eoi(pos: usize, ctx_id: ContextId) -> Self {
        Self { start: pos, len: 0, ctx_id }
    }

    /// A zero-length span pinned at this span's start, keeping this span's
    /// `ctx_id` (the context active at the start offset).
    pub fn start_point(self) -> Self {
        Self {
            start: self.start,
            len: 0,
            ctx_id: self.ctx_id,
        }
    }

    /// A zero-length span pinned at this span's end, keeping this span's
    /// `ctx_id`. A span's `ctx_id` is the context active at its *start*, so if
    /// the span crosses a `#line` directive it is not the context active at the
    /// end offset; resolve that with [`ContextMapping::context_at_offset`].
    pub fn end_point(self) -> Self {
        Self {
            start: self.start + self.len as usize,
            len: 0,
            ctx_id: self.ctx_id,
        }
    }

    fn end_offset(self) -> usize {
        self.start + self.len as usize
    }

    /// Get the context and range of this span. The context is the one active
    /// at the span's start.
    pub fn at_context<'a>(self, ctx_map: &'a ContextMapping) -> (Option<&'a SourceContext>, Range<usize>) {
        let context = self.ctx_id.idx().and_then(|id: usize| ctx_map.contexts.get(id));
        let range = self.start..(self.start + self.len as usize);
        (context, range)
    }
}

impl chumsky::span::Span for Span {
    type Context = ContextId;

    type Offset = usize;

    fn new(context: Self::Context, range: std::ops::Range<Self::Offset>) -> Self {
        Self {
            start: range.start,
            len: range.len().try_into().expect("Span length overflow"),
            ctx_id: context,
        }
    }

    fn context(&self) -> Self::Context {
        self.ctx_id
    }

    fn start(&self) -> Self::Offset {
        self.start
    }

    fn end(&self) -> Self::Offset {
        self.start + self.len as usize
    }
}

#[cfg(feature = "report")]
impl ariadne::Span for Span {
    type SourceId = ContextId;

    fn source(&self) -> &Self::SourceId {
        &self.ctx_id
    }

    fn start(&self) -> usize {
        self.start
    }

    fn end(&self) -> usize {
        self.start + self.len as usize
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// A value with an associated source span.
pub struct Spanned<T> {
    /// The wrapped value.
    pub value: T,
    /// The source span of the value.
    pub span: Span,
}

impl<T> Spanned<T> {
    /// Create a new spanned value.
    pub fn new(value: T, span: Span) -> Self {
        Spanned { value, span }
    }

    /// Create a new spanned value with a default span.
    pub fn dummy(value: T) -> Self {
        Spanned { value, span: Span::default() }
    }

    /// Map the value to a new type.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Spanned<U> {
        Spanned { value: f(self.value), span: self.span }
    }

    /// Map the value to a new type, keeping the span.
    pub fn as_ref(&self) -> Spanned<&T> {
        Spanned { value: &self.value, span: self.span }
    }

    /// Get the inner value, discarding the span.
    pub fn into_inner(self) -> T {
        self.value
    }

    /// Get a reference pair of value and span.
    pub fn as_pair(&self) -> (&T, &Span) {
        (&self.value, &self.span)
    }
}

impl<T: Default> Default for Spanned<T> {
    fn default() -> Self {
        Self::dummy(T::default())
    }
}

impl<T: std::hash::Hash> std::hash::Hash for Spanned<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.value.hash(state);
    }
}

#[cfg(feature = "dbg-pls")]
impl<T> DebugPls for Spanned<T>
where
    T: DebugPls,
{
    fn fmt(&self, f: dbg_pls::Formatter<'_>) {
        self.value.fmt(f)
    }
}

/// Token stream input type for the parser.
///
/// Like chumsky's `MappedInput` over the token slice, except for the source
/// context of the spans it builds: `MappedInput` stamps every span with the
/// end-of-input context, i.e. the *last* `#line` region of the sequence, so
/// parser-built spans (AST nodes, errors) named the wrong file whenever a
/// `#line` directive preceded the end. Here a span takes the context of its
/// first token.
#[derive(Clone, Copy)]
pub struct Tokens<'a> {
    tokens: &'a [Spanned<BalancedToken>],
    eoi: Span,
}

impl<'a> Tokens<'a> {
    /// The span of the tokens in `start..end` (token indices).
    fn span_of(&self, start: usize, end: Option<usize>) -> Span {
        let Some(first) = self.tokens.get(start) else {
            return self.eoi;
        };
        let end = match end {
            Some(end) if end > start => self.tokens[end - 1].span.end_offset(),
            Some(_) => first.span.start,
            None => self.eoi.start,
        };
        Span::new(first.span.start..end.max(first.span.start), first.span.ctx_id)
    }
}

impl<'a> Input<'a> for Tokens<'a> {
    type Span = Span;
    type Token = BalancedToken;
    type MaybeToken = &'a BalancedToken;
    type Cursor = usize;
    type Cache = Self;

    #[inline]
    fn begin(self) -> (Self::Cursor, Self::Cache) {
        (0, self)
    }

    #[inline]
    fn cursor_location(cursor: &Self::Cursor) -> usize {
        *cursor
    }

    #[inline(always)]
    unsafe fn next_maybe(cache: &mut Self::Cache, cursor: &mut Self::Cursor) -> Option<Self::MaybeToken> {
        let token = cache.tokens.get(*cursor)?;
        *cursor += 1;
        Some(&token.value)
    }

    #[inline]
    unsafe fn span(cache: &mut Self::Cache, range: Range<&Self::Cursor>) -> Self::Span {
        cache.span_of(*range.start, Some(*range.end))
    }
}

impl<'a> ExactSizeInput<'a> for Tokens<'a> {
    #[inline]
    unsafe fn span_from(cache: &mut Self::Cache, range: std::ops::RangeFrom<&Self::Cursor>) -> Self::Span {
        cache.span_of(*range.start, None)
    }
}

impl<'a> ValueInput<'a> for Tokens<'a> {
    #[inline(always)]
    unsafe fn next(cache: &mut Self::Cache, cursor: &mut Self::Cursor) -> Option<Self::Token> {
        // SAFETY: forwarded from the caller.
        unsafe { Self::next_maybe(cache, cursor) }.cloned()
    }
}

impl<'a> BorrowInput<'a> for Tokens<'a> {
    #[inline(always)]
    unsafe fn next_ref(cache: &mut Self::Cache, cursor: &mut Self::Cursor) -> Option<&'a Self::Token> {
        // SAFETY: forwarded from the caller.
        unsafe { Self::next_maybe(cache, cursor) }
    }
}

impl BalancedTokenSequence {
    /// Convert this token sequence to a parser input.
    pub fn as_input(&self) -> Tokens<'_> {
        Tokens { tokens: &self.tokens, eoi: self.eoi }
    }
}
