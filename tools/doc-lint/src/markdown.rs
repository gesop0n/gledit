//! Markdownを、検査で使うブロック・リンク・表へ分解する。

use std::ops::Range;
use std::sync::LazyLock;

use pulldown_cmark::{Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd};
use regex::Regex;

/// インラインコードなど検査しない要素の代わりに置く文字。前後の語がつながって誤検出するのを防ぐ。
pub(crate) const PLACEHOLDER: char = '\u{FFFC}';

#[derive(Clone, Copy)]
pub(crate) struct Char {
    pub value: char,
    /// 元のMarkdownでのバイト位置。
    pub offset: usize,
}

/// 段落、見出し、箇条書きの項目、表のセルのいずれか1つ分の本文。
#[derive(Default)]
pub(crate) struct Block {
    pub chars: Vec<Char>,
    pub offset: usize,
    pub heading: Option<HeadingLevel>,
    pub quoted: bool,
    /// 箇条書きの項目の先頭にあるブロックかどうか。
    pub item_lead: bool,
    /// 項目の先頭が太字のとき、太字が終わる元のMarkdownでのバイト位置。
    /// `chars` は改行の除去やURLの置き換えで短くなるため、文字数では境界を表せない。
    pub lead_strong_end: Option<usize>,
    /// 各太字が始まる元のMarkdownでのバイト位置。
    pub strong_offsets: Vec<usize>,
    pub before_list_or_code: bool,
}

impl Block {
    pub fn text(&self) -> String {
        self.chars.iter().map(|c| c.value).collect()
    }

    /// `text()` 上のバイト位置を、元のMarkdownでのバイト位置へ変換する。
    pub fn offset_at(&self, text: &str, byte: usize) -> usize {
        let index = text[..byte].chars().count();
        self.chars.get(index).map_or(self.offset, |c| c.offset)
    }
}

pub(crate) struct Link {
    pub destination: String,
    pub offset: usize,
}

pub(crate) struct Table {
    pub offset: usize,
    pub header: Vec<String>,
    pub rows: Vec<Row>,
}

pub(crate) struct Row {
    pub offset: usize,
    pub cells: Vec<String>,
}

pub(crate) struct Document {
    pub source: String,
    line_starts: Vec<usize>,
    pub blocks: Vec<Block>,
    pub links: Vec<Link>,
    pub tables: Vec<Table>,
    pub html: Vec<Range<usize>>,
    disabled: Vec<Range<usize>>,
}

impl Document {
    pub fn line_of(&self, offset: usize) -> usize {
        self.line_starts.partition_point(|&start| start <= offset)
    }

    /// `offset` を含む行を、改行を除いて返す。
    pub fn line_at(&self, offset: usize) -> &str {
        let start = self.line_starts[self.line_of(offset) - 1];
        self.source[start..].lines().next().unwrap_or_default()
    }

    pub fn is_disabled(&self, offset: usize) -> bool {
        self.disabled.iter().any(|range| range.contains(&offset))
    }

    pub fn parse(source: String) -> Self {
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        let mut builder = Builder::default();
        for (event, range) in Parser::new_ext(&source, options).into_offset_iter() {
            builder.push(&source, event, range);
        }
        builder.flush();

        let disabled = disabled_ranges(&source, &builder.html);
        let line_starts = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self {
            line_starts,
            blocks: builder.blocks,
            links: builder.links,
            tables: builder.tables,
            html: builder.html,
            disabled,
            source,
        }
    }
}

fn disabled_ranges(source: &str, html: &[Range<usize>]) -> Vec<Range<usize>> {
    static MARKER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<!--\s*doc-lint-(disable|enable)\s*-->").unwrap());

    let mut ranges = Vec::new();
    let mut start = None;
    for range in html {
        for marker in MARKER.captures_iter(&source[range.clone()]) {
            let at = range.start + marker.get(0).map_or(0, |m| m.start());
            match (&marker[1], start) {
                ("disable", None) => start = Some(at),
                ("enable", Some(from)) => {
                    ranges.push(from..at);
                    start = None;
                }
                _ => {}
            }
        }
    }
    // 閉じていない指定は、markdownlintなどと同じくファイル末尾まで除外する。
    if let Some(from) = start {
        ranges.push(from..source.len());
    }
    ranges
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    links: Vec<Link>,
    tables: Vec<Table>,
    html: Vec<Range<usize>>,
    current: Option<Block>,
    quote_depth: usize,
    in_code_block: bool,
    in_autolink: bool,
    in_table_head: bool,
    item_lead_pending: bool,
    /// 直後にリストやコードブロックが続くかを判定する、直前に閉じたブロック。
    last_closed: Option<usize>,
}

impl Builder {
    fn block(&mut self, offset: usize) -> &mut Block {
        let quoted = self.quote_depth > 0;
        let item_lead = &mut self.item_lead_pending;
        self.current.get_or_insert_with(|| Block {
            offset,
            quoted,
            item_lead: std::mem::take(item_lead),
            ..Block::default()
        })
    }

    fn append(&mut self, value: char, offset: usize) {
        self.block(offset).chars.push(Char { value, offset });
    }

    fn flush(&mut self) {
        if let Some(mut block) = self.current.take() {
            resolve_line_breaks(&mut block.chars);
            mask_bare_urls(&mut block, &mut self.links);
            self.last_closed = Some(self.blocks.len());
            self.blocks.push(block);
        }
    }

    fn push(&mut self, source: &str, event: Event<'_>, range: Range<usize>) {
        match event {
            Event::Start(tag) => self.start(source, tag, range),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                if self.in_code_block || self.in_autolink {
                    return;
                }
                let last = range.end.saturating_sub(1);
                for (i, value) in text.char_indices() {
                    self.append(value, (range.start + i).min(last));
                }
            }
            Event::Code(_) => self.append(PLACEHOLDER, range.start),
            Event::Html(_) => self.html.push(range),
            Event::InlineHtml(html) => {
                if !html.starts_with("<!--") {
                    self.append(PLACEHOLDER, range.start);
                }
                self.html.push(range);
            }
            Event::SoftBreak | Event::HardBreak => self.append('\n', range.start),
            Event::Rule => {
                self.flush();
                self.last_closed = None;
            }
            _ => {}
        }
    }

    fn start(&mut self, source: &str, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::Strong => {
                let block = self.block(range.start);
                block.strong_offsets.push(range.start);
                if block.item_lead && block.chars.is_empty() {
                    block.lead_strong_end = Some(range.end);
                }
                return;
            }
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => {
                // オートリンクは表示テキストがURLそのものなので、本文として検査しない。
                if matches!(link_type, LinkType::Autolink | LinkType::Email) {
                    self.append(PLACEHOLDER, range.start);
                    self.in_autolink = true;
                }
                self.links.push(Link {
                    destination: dest_url.into_string(),
                    offset: range.start,
                });
                return;
            }
            Tag::Image { dest_url, .. } => {
                self.links.push(Link {
                    destination: dest_url.into_string(),
                    offset: range.start,
                });
                return;
            }
            Tag::Emphasis | Tag::Strikethrough => return,
            _ => {}
        }

        self.flush();
        if let Some(index) = self.last_closed.take()
            && matches!(tag, Tag::List(_) | Tag::CodeBlock(_))
        {
            self.blocks[index].before_list_or_code = true;
        }
        match tag {
            Tag::Heading { level, .. } => self.block(range.start).heading = Some(level),
            Tag::BlockQuote(_) => {
                self.quote_depth += 1;
                self.item_lead_pending = false;
            }
            Tag::CodeBlock(_) => {
                self.in_code_block = true;
                self.item_lead_pending = false;
            }
            Tag::List(_) => self.item_lead_pending = false,
            Tag::Item => self.item_lead_pending = true,
            Tag::Table(_) => self.tables.push(Table {
                offset: range.start,
                header: Vec::new(),
                rows: Vec::new(),
            }),
            Tag::TableHead => self.in_table_head = true,
            Tag::TableRow => {
                if let Some(table) = self.tables.last_mut() {
                    table.rows.push(Row {
                        offset: range.start,
                        cells: Vec::new(),
                    });
                }
            }
            Tag::TableCell => {
                let cell = source[range].trim().replace("\\|", "|");
                if let Some(table) = self.tables.last_mut() {
                    if self.in_table_head {
                        table.header.push(cell);
                    } else if let Some(row) = table.rows.last_mut() {
                        row.cells.push(cell);
                    }
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Link => self.in_autolink = false,
            TagEnd::Image | TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {}
            _ => {
                self.flush();
                match tag {
                    TagEnd::BlockQuote(_) => self.quote_depth -= 1,
                    TagEnd::CodeBlock => self.in_code_block = false,
                    TagEnd::Item => self.item_lead_pending = false,
                    TagEnd::TableHead => self.in_table_head = false,
                    _ => {}
                }
            }
        }
    }
}

/// 日本語の行折り返しは空白にならないため取り除き、英単語同士の間だけ空白にする。
fn resolve_line_breaks(chars: &mut Vec<Char>) {
    let mut i = 0;
    while i < chars.len() {
        if chars[i].value != '\n' {
            i += 1;
            continue;
        }
        let ascii_before = i > 0 && chars[i - 1].value.is_ascii_graphic();
        let ascii_after = chars.get(i + 1).is_some_and(|c| c.value.is_ascii_graphic());
        if ascii_before && ascii_after {
            chars[i].value = ' ';
            i += 1;
        } else {
            chars.remove(i);
        }
    }
}

/// 本文から除いたURLも、リンク先の検査対象に残すため `links` へ記録する。
fn mask_bare_urls(block: &mut Block, links: &mut Vec<Link>) {
    static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://[!-~]+").unwrap());

    let text = block.text();
    let spans: Vec<(Range<usize>, &str)> = URL
        .find_iter(&text)
        .map(|m| {
            // GFMの自動リンクと同じく、末尾の句読記号はURLに含めず本文として扱う。
            let url = m
                .as_str()
                .trim_end_matches(['?', '!', '.', ',', ':', '*', '_', '~']);
            let start = text[..m.start()].chars().count();
            (start..start + url.chars().count(), url)
        })
        .collect();
    for (span, url) in spans.into_iter().rev() {
        let offset = block.chars[span.start].offset;
        links.push(Link {
            destination: url.to_string(),
            offset,
        });
        block.chars.splice(
            span,
            [Char {
                value: PLACEHOLDER,
                offset,
            }],
        );
    }
}
