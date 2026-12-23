//! The Documents reader's block cut, on the server. `#3398 highlighted-paragraph-hold`.
//!
//! A document is not a channel message, and the page does not draw it with the channel renderer:
//! the reader has its own block model (`documentReadBlocks` in
//! `web/src/view/documents/blocks.ts`, mirroring `renderDocumentMarkdown`), under which a
//! heading, a paragraph, a quote, a code fence and a table are a block each, every list item is a
//! block of its own, and a rule is none. Speech used to cut a document with [`super::source_blocks`]
//! anyway, which was wrong twice over. Past [`super::MAX_RENDERED_BYTES`] that path does not parse
//! at all and answers blank-line runs, so a long document's spoken blocks fell hundreds of blocks
//! behind the drawn ones and the reading light named the wrong element. Under the bound it parsed
//! CommonMark, which disagrees with the reader about ordinary things: a link reference draws
//! nothing there and a paragraph here, a tilde fence is code there and prose here, a lazy
//! continuation stays in its item there and ends the list here.
//!
//! So the server cuts a document the way the reader draws it, at every size, and element N of a
//! prepared read is drawn block N. Channel messages and Discuss summaries keep
//! [`super::source_blocks`], because chat rendering is what draws those.
//!
//! This module mirrors the page's SPLITTING step for step and nothing else. It does not mirror what
//! the page says of a block: each block carries source for the server's own speech rules, so a
//! fence is described and a table is read a row at a time however long the document is. One
//! fixture, `tests/fixtures/document_blocks.json`, holds both cuts to the same cases, including a
//! document generated well past 16 KiB.
//!
//! The work is one linear pass over the lines, which is what makes it safe at document size
//! where the channel renderer is not.

use super::{item_source, BlockKind, SourceBlock};

/// Whether `ch` is whitespace to the page: the set JavaScript's `trim` removes, which is also
/// what its `\s` matches. It is spelled out because Rust's `char::is_whitespace` is a different
/// set at exactly two characters, and either one shifts a block boundary. A byte order mark
/// (`U+FEFF`) is whitespace there and not here, so `#\u{feff}Title` is a heading; a next-line
/// (`U+0085`) is whitespace here and not there, so `#\u{85}Title` is prose.
fn javascript_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{9}'..='\u{d}'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `line` as the page's `trim` leaves it.
fn trimmed(line: &str) -> &str {
    line.trim_matches(javascript_space)
}

/// The `(.*)$` of a page pattern, after its `\s+`: one space at least, the run taken whole, then
/// the rest of the line. The page's `.` matches no line terminator, and a line here can still hold
/// `U+2028` or `U+2029` inside it, so a heading or an item holding one past its first spaces
/// matches nothing and falls through to prose. Taking fewer spaces cannot rescue it, since the
/// terminator would still be in the capture; the prefix patterns in [`starts_block`] have no
/// capture and do match such a line, which is how the page ends a paragraph at one and then draws
/// it as a paragraph of its own.
fn captured_after_space(rest: &str) -> Option<&str> {
    if !rest.starts_with(javascript_space) {
        return None;
    }
    let capture = rest.trim_start_matches(javascript_space);
    (!capture.contains(['\n', '\r', '\u{2028}', '\u{2029}'])).then_some(capture)
}

/// How many `#` open `line`.
fn hashes(line: &str) -> usize {
    line.bytes().take_while(|byte| *byte == b'#').count()
}

/// The page's `/^(#{1,6})\s+(.*)$/`: the marks and the words. Seven marks match nothing, because
/// however many the pattern takes, a `#` follows where a space has to be.
fn heading(line: &str) -> Option<(usize, &str)> {
    let marks = hashes(line);
    if !(1..=6).contains(&marks) {
        return None;
    }
    Some((marks, captured_after_space(&line[marks..])?))
}

/// A heading's words without the closing marks the reader does not draw: the page's
/// `/\s+#+\s*$/`. The marks need a space before them, so `C#` keeps its own.
fn without_closing_marks(words: &str) -> &str {
    let bare = words.trim_end_matches(javascript_space);
    let before_marks = bare.trim_end_matches('#');
    let before_space = before_marks.trim_end_matches(javascript_space);
    if before_marks.len() == bare.len() || before_space.len() == before_marks.len() {
        words
    } else {
        before_space
    }
}

/// The page's rule, `/^(-{3,}|\*{3,}|_{3,})$/`: three or more of one mark and nothing else.
fn is_rule(line: &str) -> bool {
    ['-', '*', '_']
        .iter()
        .any(|mark| line.len() >= 3 && line.chars().all(|ch| ch == *mark))
}

/// The words of the page's unordered item, `/^[-*+]\s+(.*)$/`.
fn unordered(line: &str) -> Option<&str> {
    line.strip_prefix(['-', '*', '+'])
        .and_then(captured_after_space)
}

/// The marker and words of the page's ordered item, `/^\d{1,9}[.)]\s+(.*)$/`. Its `\d` is ASCII,
/// and ten digits match nothing, because a digit follows however many the pattern takes.
fn ordered(line: &str) -> Option<(&str, &str)> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=9).contains(&digits) {
        return None;
    }
    let rest = line[digits..].strip_prefix(['.', ')'])?;
    Some((&line[..=digits], captured_after_space(rest)?))
}

/// Whether `line` opens a heading or an item by its marker alone, which is all [`starts_block`]
/// asks: the page's `/^#{1,6}\s+/`, `/^[-*+]\s+/` and `/^\d{1,9}[.)]\s+/`, with no capture to fail.
fn opens_marked_block(line: &str) -> bool {
    let spaced = |rest: Option<&str>| rest.is_some_and(|rest| rest.starts_with(javascript_space));
    let marks = hashes(line);
    if (1..=6).contains(&marks) && spaced(Some(&line[marks..])) {
        return true;
    }
    if spaced(line.strip_prefix(['-', '*', '+'])) {
        return true;
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    (1..=9).contains(&digits) && spaced(line[digits..].strip_prefix(['.', ')']))
}

/// The cells of one table row, the framing pipes dropped and each cell trimmed, as the reader
/// draws them. An empty row is one empty cell, there and here.
fn table_cells(line: &str) -> Vec<&str> {
    let text = trimmed(line);
    let text = text.strip_prefix('|').unwrap_or(text);
    let text = text.strip_suffix('|').unwrap_or(text);
    text.split('|').map(trimmed).collect()
}

/// Whether `line` is a table's header separator: every cell dashes, with a colon at either end or
/// neither. One cell is enough, so a plain `---` under a piped line heads a table.
fn is_separator_row(line: &str) -> bool {
    table_cells(line).into_iter().all(|cell| {
        let dashes = cell.strip_prefix(':').unwrap_or(cell);
        let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
        !dashes.is_empty() && dashes.chars().all(|ch| ch == '-')
    })
}

/// Whether a table starts at `at`: a piped line over a separator row. The rows under it need not
/// match its width, and the reader draws whatever cells they hold.
fn is_table_start(lines: &[&str], at: usize) -> bool {
    lines[at].contains('|') && lines.get(at + 1).is_some_and(|next| is_separator_row(next))
}

/// Whether the line at `at` opens a block of its own, ending any paragraph or list.
fn starts_block(lines: &[&str], at: usize) -> bool {
    let line = trimmed(lines[at]);
    line.starts_with("```")
        || opens_marked_block(line)
        || is_rule(line)
        || line.starts_with('>')
        || is_table_start(lines, at)
}

/// A quoted line without its `>` and at most one space after it.
fn quoted(line: &str) -> &str {
    let rest = &line[1..];
    match rest.chars().next() {
        Some(ch) if javascript_space(ch) => &rest[ch.len_utf8()..],
        _ => rest,
    }
}

/// One item's source as its list opens it, or `None` where `line` opens no item of that kind. An
/// ordered item keeps the marker it was written with, `2.` or `2)`, because the number is part of
/// what the list says. An unordered one is put back behind `- ` whatever bullet and spacing it
/// had, so [`item_source`] takes the bullet off and says a task's box in words, exactly as it does
/// for a channel message. The page's own text drops both markers; the server's speech has always
/// kept the number, and this cut is no place to lose it.
fn opened_item(line: &str, is_ordered: bool) -> Option<String> {
    if is_ordered {
        let (marker, words) = ordered(line)?;
        Some(format!("{marker} {words}"))
    } else {
        Some(format!("- {}", unordered(line)?))
    }
}

/// The blocks the Documents reader draws `markdown` as, in drawn order, each with the source the
/// server's speech rules say it from. `#3398 highlighted-paragraph-hold`; see the module note.
///
/// The cut is `documentReadBlocks` step for step, in its order, because the order decides ties: a
/// fence, then a heading, then a rule (no block), then a table, which is why a quoted piped line
/// over a separator is a table, then a quote, then a list, then prose. A block that draws no words
/// — an empty fence, a bare `>` — still counts, since the page drew an element for it.
///
/// Each source keeps what the speech rules need of it, and lines stay lines, which is what lets a
/// paragraph of typed `•` bullets still be read in a piece per bullet:
///
/// - **Code** keeps its fences, so the speech rules describe it rather than reading its
///   punctuation. The closing fence is written back as a plain one, because the reader draws
///   nothing of whatever followed it on that line, and an unterminated fence gets none.
/// - **Table** keeps its rows as written, header and separator included, so it can be read a row
///   at a time under its header.
/// - **Heading** keeps its marks, which earn it a sentence of its own, and loses the closing
///   marks nobody drew.
/// - **Quote** loses one `>` a line, as the reader draws it.
/// - **Item** keeps an ordered marker and loses its bullet, a task's box said in words; an
///   indented continuation joins it on a line of its own.
/// - **Paragraph** is its lines trimmed, dressing and all, for the speech rules to take off.
#[must_use]
pub fn document_source_blocks(markdown: &str) -> Vec<SourceBlock> {
    // The page's own normalisation, in its order: a NUL between a carriage return and its newline
    // still leaves one line break.
    let text = markdown
        .replace('\0', "")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let mut blocks = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let line = trimmed(lines[at]);
        if line.is_empty() {
            at += 1;
            continue;
        }
        // Only backticks fence code here, and any line opening with three of them closes one,
        // whatever else it says: a four-backtick fence is not a longer fence to this reader.
        if line.starts_with("```") {
            let mut kept = vec![line];
            at += 1;
            while at < lines.len() && !trimmed(lines[at]).starts_with("```") {
                kept.push(lines[at]);
                at += 1;
            }
            if at < lines.len() {
                kept.push("```");
                at += 1;
            }
            blocks.push(SourceBlock {
                kind: BlockKind::Code,
                source: kept.join("\n"),
            });
            continue;
        }
        if let Some((marks, words)) = heading(line) {
            blocks.push(SourceBlock {
                kind: BlockKind::Heading,
                source: format!("{} {}", "#".repeat(marks), without_closing_marks(words)),
            });
            at += 1;
            continue;
        }
        if is_rule(line) {
            at += 1;
            continue;
        }
        if is_table_start(&lines, at) {
            let mut rows = vec![line, trimmed(lines[at + 1])];
            at += 2;
            while at < lines.len() {
                let row = trimmed(lines[at]);
                if row.is_empty() || !row.contains('|') {
                    break;
                }
                rows.push(row);
                at += 1;
            }
            blocks.push(SourceBlock {
                kind: BlockKind::Table,
                source: rows.join("\n"),
            });
            continue;
        }
        if line.starts_with('>') {
            let mut quote = Vec::new();
            while at < lines.len() {
                let quote_line = trimmed(lines[at]);
                if !quote_line.starts_with('>') {
                    break;
                }
                quote.push(quoted(quote_line));
                at += 1;
            }
            blocks.push(SourceBlock {
                kind: BlockKind::Quote,
                source: quote.join("\n"),
            });
            continue;
        }
        let list = if unordered(line).is_some() {
            Some(false)
        } else if ordered(line).is_some() {
            Some(true)
        } else {
            None
        };
        if let Some(is_ordered) = list {
            let mut items: Vec<String> = Vec::new();
            while at < lines.len() {
                let raw = lines[at];
                let item_line = trimmed(raw);
                if item_line.is_empty() {
                    break;
                }
                if let Some(item) = opened_item(item_line, is_ordered) {
                    items.push(item);
                    at += 1;
                    continue;
                }
                // As the reader: a block of its own (an item of the other kind included) ends the
                // list, and so does prose at the left margin. An indented line is the current
                // item wrapped over source lines and joins it. Indented means a space or a tab,
                // the one place the page does not mean its whole whitespace set.
                if starts_block(&lines, at) || !raw.starts_with([' ', '\t']) || items.is_empty() {
                    break;
                }
                let current = items.last_mut().expect("a continuation has an item");
                current.push('\n');
                current.push_str(item_line);
                at += 1;
            }
            blocks.extend(items.iter().map(|item| SourceBlock {
                kind: BlockKind::Item,
                source: item_source(item),
            }));
            continue;
        }
        let mut paragraph = Vec::new();
        while at < lines.len() {
            let prose = trimmed(lines[at]);
            if prose.is_empty() {
                break;
            }
            // The first line is taken whatever it opens, which is what leaves a line whose marker
            // matched and whose words did not (see `captured_after_space`) as prose.
            if !paragraph.is_empty() && starts_block(&lines, at) {
                break;
            }
            paragraph.push(prose);
            at += 1;
        }
        blocks.push(SourceBlock {
            kind: BlockKind::Paragraph,
            source: paragraph.join("\n"),
        });
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `#3398 highlighted-paragraph-hold`: the cases the page's `documentReadBlocks` and its
    /// renderer are held to as well (`tests/js/view/documents-blocks.test.mjs`), so a change to
    /// either cut that the other does not make is red on one side or the other.
    const FIXTURE: &str = include_str!("../../tests/fixtures/document_blocks.json");

    fn fixture() -> serde_json::Value {
        serde_json::from_str(FIXTURE).expect("the fixture is JSON")
    }

    /// One fixture block list, as each block's kind and the marker its words must hold.
    fn expected(blocks: &serde_json::Value) -> Vec<(String, Option<String>)> {
        blocks
            .as_array()
            .expect("blocks")
            .iter()
            .map(|block| {
                (
                    block["kind"].as_str().expect("kind").to_owned(),
                    block["marker"].as_str().map(str::to_owned),
                )
            })
            .collect()
    }

    /// Hold one document's cut to its kinds in order, and each block to its marker. A block with
    /// no marker draws no words, which here means a source holding nothing but fences and space:
    /// it still has to be there, at its index, because the page drew an element for it.
    fn check(name: &str, markdown: &str, wanted: &[(String, Option<String>)]) {
        let blocks = document_source_blocks(markdown);
        let kinds: Vec<String> = blocks
            .iter()
            .map(|block| {
                serde_json::to_value(block.kind)
                    .expect("kind")
                    .as_str()
                    .expect("a kind is a word")
                    .to_owned()
            })
            .collect();
        let wanted_kinds: Vec<&str> = wanted.iter().map(|(kind, _)| kind.as_str()).collect();
        assert_eq!(kinds, wanted_kinds, "{name}: {blocks:#?}");
        for (at, (block, (_, marker))) in blocks.iter().zip(wanted).enumerate() {
            match marker {
                Some(marker) => assert!(
                    block.source.contains(marker.as_str()),
                    "{name} block {at} does not hold {marker}: {:?}",
                    block.source
                ),
                None => assert!(
                    block.source.replace('`', "").trim().is_empty(),
                    "{name} block {at} was to draw no words: {:?}",
                    block.source
                ),
            }
        }
    }

    #[test]
    fn a_document_is_cut_as_the_reader_draws_it() {
        let fixture = fixture();
        let cases = fixture["cases"].as_array().expect("cases");
        assert!(cases.len() >= 20, "the fixture lost its cases");
        for case in cases {
            check(
                case["name"].as_str().expect("name"),
                case["markdown"].as_str().expect("markdown"),
                &expected(&case["blocks"]),
            );
        }
    }

    /// A generated section or marker, its `{n}` the section's three-digit count.
    fn expand(text: &str, at: usize) -> String {
        text.replace("{n}", &format!("{at:03}"))
    }

    #[test]
    fn a_document_past_the_channel_renderer_bound_keeps_every_drawn_block() {
        // The reported case: past the bound the channel cut answers blank-line runs, so this
        // document's spoken blocks were a handful against the reader's hundreds.
        let fixture = fixture();
        let generated = &fixture["generated"];
        let repeat =
            usize::try_from(generated["repeat"].as_u64().expect("repeat")).expect("repeat fits");
        let section = generated["section"].as_str().expect("section");
        let join = generated["join"].as_str().expect("join");
        let markdown = (0..repeat)
            .map(|at| expand(section, at))
            .collect::<Vec<_>>()
            .join(join);
        assert!(
            markdown.len() > crate::render::MAX_RENDERED_BYTES,
            "{} bytes is not past the bound this case is about",
            markdown.len()
        );
        let one = expected(&generated["blocks"]);
        let wanted: Vec<(String, Option<String>)> = (0..repeat)
            .flat_map(|at| {
                one.iter().map(move |(kind, marker)| {
                    (
                        kind.clone(),
                        marker.as_deref().map(|marker| expand(marker, at)),
                    )
                })
            })
            .collect();
        assert_eq!(
            document_source_blocks(&markdown).len(),
            repeat * one.len(),
            "the drawn blocks, not the blank-line runs"
        );
        check("generated", &markdown, &wanted);
    }

    #[test]
    fn each_block_keeps_the_source_the_speech_rules_need() {
        // The cut is the reader's; what a block says is still the server's, so a fence keeps its
        // fences to be described, a table keeps its header to be read a row at a time, a number
        // and a task's box survive, and lines stay lines.
        let markdown = "# Title ##\nprose\n• typed\n- [ ] open\n  continuation\n2) numbered\n\
                        > quoted\n>\n> more\n```rust\n  let x = 1;\n``` trailing\n\
                        | Name | Count |\n| --- | --- |\n| alpha | 2 |\n";
        let block = |kind, source: &str| SourceBlock {
            kind,
            source: source.to_owned(),
        };
        let blocks = document_source_blocks(markdown);
        assert_eq!(
            blocks,
            [
                block(BlockKind::Heading, "# Title"),
                block(BlockKind::Paragraph, "prose\n• typed"),
                block(BlockKind::Item, "To do: open\ncontinuation"),
                block(BlockKind::Item, "2) numbered"),
                block(BlockKind::Quote, "quoted\n\nmore"),
                block(BlockKind::Code, "```rust\n  let x = 1;\n```"),
                block(
                    BlockKind::Table,
                    "| Name | Count |\n| --- | --- |\n| alpha | 2 |"
                ),
            ]
        );
        // A typed bullet is still a line of its paragraph, so it is still a piece of its own.
        assert_eq!(
            crate::render::read_pieces(&blocks[1].source, false),
            ["prose", "• typed"]
        );
        // Whatever bullet and spacing an item had, and a fence nobody closed.
        let sources = |markdown: &str| {
            document_source_blocks(markdown)
                .into_iter()
                .map(|block| block.source)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            sources("+   plus\n*\tstar\n- [x] done\n"),
            ["plus", "star", "Done: done"]
        );
        assert_eq!(sources("```rust\ncode"), ["```rust\ncode"]);
        assert_eq!(sources("```\n```\n>\n"), ["```\n```", ""]);
    }
}
