//! 括弧とクォートの対応（ADR-0014）。
//!
//! 構文は解析せず、区切り記号だけで文字列、文字リテラル、コメントを見分ける。その中の括弧は、
//! カーソルも同じ中にある場合を除いて数えない。

use std::ops::Range;
use std::path::Path;

use crate::buffer::TextBuffer;
use crate::position::ByteOffset;

const BRACKETS: [(u8, u8); 3] = [(b'(', b')'), (b'{', b'}'), (b'[', b']')];

/// ファイル名で決まる、文字列とコメントの書き方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Syntax {
    /// raw stringは複数行にわたる。
    Go,
    /// JavaScriptとTypeScript。`'...'` も文字列で、テンプレートリテラルは複数行にわたる。
    Js,
    /// Rust、C、C++、Javaと、名前のないバッファ。
    #[default]
    SlashComments,
    /// `//` は属性の更新演算子で、コメントではない。
    Nix,
    Plain,
}

impl Syntax {
    pub(crate) fn for_path(path: &Path) -> Self {
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("go") => Self::Go,
            Some("js" | "jsx" | "ts" | "tsx") => Self::Js,
            Some("rs" | "c" | "h" | "cc" | "cpp" | "hpp" | "java") => Self::SlashComments,
            Some("nix") => Self::Nix,
            _ => Self::Plain,
        }
    }
}

/// 文字列、文字リテラル、コメントの1つ分。
struct Literal {
    /// 区切り記号を含む範囲。
    outer: Range<usize>,
    /// 区切り記号を除いた範囲。
    inner: Range<usize>,
    /// 閉じているGoのraw stringか、JavaScriptのテンプレートリテラルか。
    backtick: bool,
}

/// 引用符で始まる文字列の長さ。同じ行で閉じていなければ `None`。
fn quoted_len(source: &[u8]) -> Option<usize> {
    let quote = source[0];
    let mut at = 1;
    while let Some(&byte) = source.get(at) {
        match byte {
            b'\n' => break,
            b'\\' if source.get(at + 1) != Some(&b'\n') => at += 2,
            _ if byte == quote => return Some(at + 1),
            _ => at += 1,
        }
    }
    None
}

/// `` ` `` で始まる、複数行にわたる文字列の長さ。閉じていなければ `None`。
fn backtick_len(source: &[u8], escapes: bool) -> Option<usize> {
    let mut at = 1;
    while let Some(&byte) = source.get(at) {
        match byte {
            b'\\' if escapes => at += 2,
            b'`' => return Some(at + 1),
            _ => at += 1,
        }
    }
    None
}

/// Nixの `''` で始まるインデント文字列の長さ。閉じていなければ `None`。
fn indented_string_len(source: &[u8]) -> Option<usize> {
    let mut at = 2;
    while at < source.len() {
        match &source[at..] {
            // `'''` `''$` `''\n` はエスケープ。
            [b'\'', b'\'', b'\\', ..] => at += 4,
            [b'\'', b'\'', b'\'' | b'$', ..] => at += 3,
            [b'\'', b'\'', ..] => return Some(at + 2),
            _ => at += 1,
        }
    }
    None
}

/// `'` で始まる文字リテラルの長さ。Rustのlifetimeや英語のアポストロフィは `None`。
fn char_len(source: &[u8]) -> Option<usize> {
    let close = match *source.get(1)? {
        b'\'' | b'\r' | b'\n' => return None,
        // `\n` `\'` `\x28` `(` `\u{28}` などのエスケープ。
        b'\\' => {
            let digits = source.get(3..)?.iter().take(10);
            3 + digits
                .take_while(|&&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'{' | b'}'))
                .count()
        }
        // UTF-8の1文字分。
        first => match first {
            0xf0.. => 5,
            0xe0.. => 4,
            0xc0.. => 3,
            _ => 2,
        },
    };
    (source.get(close) == Some(&b'\'')).then_some(close + 1)
}

/// `source` の `at` から始まる文字列やコメントの、長さ、開きと閉じの区切り記号の長さ、
/// 閉じているバッククォートの文字列かどうか。
fn literal_from(source: &[u8], at: usize, syntax: Syntax) -> Option<(usize, usize, usize, bool)> {
    let (before, rest) = source.split_at(at);
    // `\` に続く区切り記号は、正規表現の一部とみなす。
    let escaped = before.ends_with(b"\\");
    // 閉じる区切り記号がなければ末尾まで中身とする。表示範囲より下で閉じる場合もこうなる。
    let unclosed = |open| (rest.len(), open, 0, false);
    let to_line_end = || {
        let end = rest.iter().position(|&byte| byte == b'\n');
        end.unwrap_or(rest.len())
    };
    match rest {
        [b'"', ..] => Some((quoted_len(rest)?, 1, 1, false)),
        // Nixの `x''` は識別子。
        [b'\'', b'\'', ..] if syntax == Syntax::Nix => {
            let in_name = before.last().is_some_and(|&byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'\'')
            });
            let closed = indented_string_len(rest).map(|len| (len, 2, 2, false));
            (!in_name).then(|| closed.unwrap_or_else(|| unclosed(2)))
        }
        [b'\'', ..] => match syntax {
            Syntax::Js => Some((quoted_len(rest)?, 1, 1, false)),
            Syntax::Nix => None,
            _ => Some((char_len(rest)?, 1, 1, false)),
        },
        [b'#', ..] if syntax == Syntax::Nix => Some((to_line_end(), 1, 0, false)),
        // `:` に続く `//` はURLとみなす。
        [b'/', b'/', ..]
            if matches!(syntax, Syntax::Go | Syntax::Js | Syntax::SlashComments)
                && !escaped
                && !before.ends_with(b":") =>
        {
            Some((to_line_end(), 2, 0, false))
        }
        [b'/', b'*', tail @ ..] if syntax != Syntax::Plain && !escaped => {
            let end = tail.windows(2).position(|pair| pair == b"*/");
            Some(end.map_or_else(|| unclosed(2), |end| (end + 4, 2, 2, false)))
        }
        [b'`', ..] if syntax == Syntax::Go => {
            let closed = backtick_len(rest, false).map(|len| (len, 1, 1, true));
            Some(closed.unwrap_or_else(|| unclosed(1)))
        }
        [b'`', ..] if syntax == Syntax::Js && !escaped => {
            let closed = backtick_len(rest, true).map(|len| (len, 1, 1, true));
            Some(closed.unwrap_or_else(|| unclosed(1)))
        }
        _ => None,
    }
}

/// `source` の文字列、文字リテラル、コメントを前から順に返す。
fn literals(source: &[u8], syntax: Syntax) -> impl Iterator<Item = Literal> {
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < source.len() {
            let Some((len, open, close, backtick)) = literal_from(source, at, syntax) else {
                at += 1;
                continue;
            };
            let start = at;
            at += len;
            return Some(Literal {
                outer: start..at,
                inner: start + open..at - close,
                backtick,
            });
        }
        None
    })
}

/// 括弧を調べる範囲の本文と、その中の文字列やコメント。位置は範囲の先頭から数える。
struct Scanned {
    source: Vec<u8>,
    literals: Vec<Literal>,
}

impl Scanned {
    fn new(buf: &TextBuffer, syntax: Syntax, range: Range<ByteOffset>) -> Self {
        let source: Vec<u8> = buf.bytes(range).collect();
        let literals = literals(&source, syntax).collect();
        Self { source, literals }
    }

    /// `at` を中に含む文字列やコメントの、区切り記号を除いた範囲。
    fn literal_at(&self, at: usize) -> Option<Range<usize>> {
        self.literals
            .iter()
            .map(|literal| &literal.inner)
            .find(|inner| inner.contains(&at))
            .cloned()
    }

    /// 文字列やコメントの中身を消した本文。
    fn code(&self) -> Vec<u8> {
        let mut code = self.source.clone();
        for literal in &self.literals {
            code[literal.inner.clone()].fill(0);
        }
        code
    }
}

/// `byte` が括弧なら、その組と開き括弧かどうか。
fn bracket(byte: u8) -> Option<((u8, u8), bool)> {
    BRACKETS
        .into_iter()
        .find(|&(open, close)| byte == open || byte == close)
        .map(|pair| (pair, byte == pair.0))
}

pub(crate) fn is_bracket(buf: &TextBuffer, at: ByteOffset) -> bool {
    buf.bytes(at..buf.byte_len())
        .next()
        .and_then(bracket)
        .is_some()
}

/// `from` より前にある、対応する閉じ括弧がまだない開き括弧のうち、最も近いもの。
fn find_open(source: &[u8], from: usize, (open, close): (u8, u8)) -> Option<usize> {
    let mut depth = 0usize;
    for (at, &byte) in source[..from].iter().enumerate().rev() {
        if byte == close {
            depth += 1;
        } else if byte == open {
            if depth == 0 {
                return Some(at);
            }
            depth -= 1;
        }
    }
    None
}

/// `opened` にある開き括弧に対応する閉じ括弧。
fn find_close(source: &[u8], opened: usize, (open, close): (u8, u8)) -> Option<usize> {
    let mut depth = 0usize;
    for (at, &byte) in source.iter().enumerate().skip(opened + 1) {
        if byte == open {
            depth += 1;
        } else if byte == close {
            if depth == 0 {
                return Some(at);
            }
            depth -= 1;
        }
    }
    None
}

/// `at` にある括弧の相手。
fn partner(source: &[u8], at: usize) -> Option<usize> {
    let (pair, opens) = bracket(*source.get(at)?)?;
    if opens {
        find_close(source, at, pair)
    } else {
        find_open(source, at, pair)
    }
}

/// `at` にある括弧の相手。`within` の外は調べないため、`within` より前から続くraw stringや
/// ブロックコメントは区別できない。
pub(crate) fn matching_bracket(
    buf: &TextBuffer,
    syntax: Syntax,
    at: ByteOffset,
    within: Range<ByteOffset>,
) -> Option<ByteOffset> {
    let at = at.0.checked_sub(within.start.0)?;
    let start = within.start.0;
    let scanned = Scanned::new(buf, syntax, within);
    let found = match scanned.literal_at(at) {
        Some(inner) => inner.start + partner(&scanned.source[inner.clone()], at - inner.start)?,
        None => partner(&scanned.code(), at)?,
    };
    Some(ByteOffset(start + found))
}

/// `source` の `from..end` にある最初の括弧。
fn next_bracket(source: &[u8], from: usize, end: usize) -> Option<usize> {
    let ahead = source.get(from..end)?;
    let at = ahead.iter().position(|&byte| bracket(byte).is_some())?;
    Some(from + at)
}

/// `%` の移動先。`from` が括弧でなければ、同じ行の後ろにある最初の括弧の相手へ移る。
pub(crate) fn percent_target(
    buf: &TextBuffer,
    syntax: Syntax,
    from: ByteOffset,
) -> Option<ByteOffset> {
    let end = buf.line_end_byte(buf.byte_to_point(from).line)?.0;
    let scanned = Scanned::new(buf, syntax, ByteOffset::ZERO..buf.byte_len());
    if let Some(inner) = scanned.literal_at(from.0) {
        let source = &scanned.source[inner.clone()];
        let line_end = end.min(inner.end) - inner.start;
        // Vimと同じく、中で最初に見つかる括弧に相手がなければ移動しない。
        if let Some(at) = next_bracket(source, from.0 - inner.start, line_end) {
            return partner(source, at).map(|found| ByteOffset(inner.start + found));
        }
    }
    let code = scanned.code();
    partner(&code, next_bracket(&code, from.0, end)?).map(ByteOffset)
}

/// `source` の中で、入れ子が `count` 段目になる最初の開き括弧。
fn open_ahead(source: &[u8], (open, close): (u8, u8), count: usize) -> Option<usize> {
    let mut depth = 0isize;
    for (at, &byte) in source.iter().enumerate() {
        if byte == open {
            depth += 1;
            if usize::try_from(depth) == Ok(count) {
                return Some(at);
            }
        } else if byte == close {
            depth -= 1;
        }
    }
    None
}

/// [`enclosing_brackets`] を、文字列やコメントを区別せずに `source` の中で行う。
fn enclosing_in(
    source: &[u8],
    cursor: usize,
    line_end: usize,
    pair: (u8, u8),
    count: usize,
) -> Option<(usize, usize)> {
    let closing = |opened| find_close(source, opened, pair);
    let innermost = if source.get(cursor) == Some(&pair.0) {
        Some(cursor)
    } else {
        find_open(source, cursor, pair)
    };
    // 内側の開き括弧が閉じていなければ、外側の開き括弧も閉じていない。
    let opened = match innermost.filter(|&opened| closing(opened).is_some()) {
        Some(mut opened) => {
            for _ in 1..count {
                opened = find_open(source, opened, pair)?;
            }
            opened
        }
        None => cursor + open_ahead(source.get(cursor..line_end)?, pair, count)?,
    };
    Some((opened, closing(opened)?))
}

/// `cursor` を囲む `pair` の組のうち、内側から `count` 番目の位置。カーソルが括弧の上にある
/// 場合は、その括弧の組を1番目にする。囲む組がなければ、Vimと同じく後ろを調べて入れ子が
/// `count` 段目になる最初の組を対象にする。開き括弧を探すのは同じ行だけ。
pub(crate) fn enclosing_brackets(
    buf: &TextBuffer,
    syntax: Syntax,
    cursor: ByteOffset,
    pair: (u8, u8),
    mut count: usize,
) -> Option<(ByteOffset, ByteOffset)> {
    let end = buf.line_end_byte(buf.byte_to_point(cursor).line)?.0;
    let scanned = Scanned::new(buf, syntax, ByteOffset::ZERO..buf.byte_len());
    if let Some(inner) = scanned.literal_at(cursor.0) {
        let source = &scanned.source[inner.clone()];
        let line_end = end.min(inner.end) - inner.start;
        let find = |level| enclosing_in(source, cursor.0 - inner.start, line_end, pair, level);
        // 文字列やコメントの中の組を内側から数え、足りない分は外の組を数える。
        let levels = (1..=count).map_while(find).count();
        if levels == count {
            return find(count).map(|(open, close)| {
                (
                    ByteOffset(inner.start + open),
                    ByteOffset(inner.start + close),
                )
            });
        }
        count -= levels;
    }
    enclosing_in(&scanned.code(), cursor.0, end, pair, count)
        .map(|(open, close)| (ByteOffset(open), ByteOffset(close)))
}

/// 1行の中で、`column` を含む `quote` の組か、その後ろにある最初の組のバイト位置。クォートは
/// 行頭から順に2つずつ組にする。バックスラッシュのエスケープは、Goのraw stringを表す
/// バッククォートでは扱わない。
pub(crate) fn quote_pair(line: &str, column: usize, quote: char) -> Option<(usize, usize)> {
    let escapes = quote != '`';
    let mut opened = None;
    let mut escaped = false;
    for (at, ch) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if escapes && ch == '\\' {
            escaped = true;
        } else if ch == quote {
            match opened.take() {
                None => opened = Some(at),
                Some(start) if at >= column => return Some((start, at)),
                Some(_) => {}
            }
        }
    }
    None
}

/// GoとJavaScriptの本文で、`cursor` を含むか同じ行の後ろから始まるバッククォートの組の位置。
/// raw stringとテンプレートリテラルは複数行にわたるため、文書の先頭から調べる。ほかの文字列や
/// コメントの中のバッククォートは、その中の同じ行だけで組にする。
pub(crate) fn backtick_pair(
    buf: &TextBuffer,
    syntax: Syntax,
    cursor: ByteOffset,
) -> Option<(ByteOffset, ByteOffset)> {
    let source: Vec<u8> = buf.bytes(ByteOffset::ZERO..buf.byte_len()).collect();
    let line = buf.byte_to_point(cursor).line;
    let line_start = buf.line_start_byte(line)?.0;
    let line_end = buf.line_end_byte(line)?.0;
    for Literal {
        outer, backtick, ..
    } in literals(&source, syntax)
    {
        if outer.end <= cursor.0 {
            continue;
        }
        if outer.start > line_end {
            break;
        }
        if backtick {
            return Some((ByteOffset(outer.start), ByteOffset(outer.end - 1)));
        }
        if outer.start <= cursor.0 {
            let start = outer.start.max(line_start);
            let text = buf.slice_to_string(ByteOffset(start)..ByteOffset(outer.end.min(line_end)));
            if let Some((open, close)) = quote_pair(&text, cursor.0 - start, '`') {
                return Some((ByteOffset(start + open), ByteOffset(start + close)));
            }
        }
    }
    None
}
