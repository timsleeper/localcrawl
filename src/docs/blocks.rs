//! A small block model shared by the word-processing and presentation
//! converters, and its Markdown rendering.

use super::text::{collapse_whitespace, gfm_table};

/// Maximum nesting level rendered for list items.
pub(crate) const MAX_LIST_LEVEL: usize = 8;

/// A block-level piece of converted content.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Block {
    /// A heading of level 1..=6 (clamped when rendered).
    Heading(usize, String),
    /// A plain paragraph (may contain inline Markdown and line breaks).
    Para(String),
    /// A bullet list item at the given nesting level.
    ListItem(usize, String),
    /// A table; the first row is the header.
    Table(Vec<Vec<String>>),
}

impl Block {
    /// The block's text with Markdown structure flattened to a single line;
    /// used when a block ends up inside a table cell.
    pub(crate) fn plain_text(&self) -> String {
        match self {
            Block::Heading(_, t) | Block::Para(t) | Block::ListItem(_, t) => collapse_whitespace(t),
            Block::Table(rows) => {
                let cells: Vec<String> = rows
                    .iter()
                    .flatten()
                    .map(|c| collapse_whitespace(c))
                    .filter(|c| !c.is_empty())
                    .collect();
                cells.join(" ")
            }
        }
    }
}

/// Renders blocks as Markdown. Consecutive list items form a tight list;
/// every other pair of blocks is separated by a blank line.
pub(crate) fn render_blocks(blocks: &[Block]) -> String {
    let mut out = String::new();
    let mut prev_was_item = false;
    for block in blocks {
        let rendered = render_block(block);
        if rendered.trim().is_empty() {
            continue;
        }
        let is_item = matches!(block, Block::ListItem(..));
        if !out.is_empty() {
            out.push_str(if is_item && prev_was_item {
                "\n"
            } else {
                "\n\n"
            });
        }
        out.push_str(&rendered);
        prev_was_item = is_item;
    }
    out
}

/// Renders a single block.
fn render_block(block: &Block) -> String {
    match block {
        Block::Heading(level, text) => {
            let level = (*level).clamp(1, 6);
            format!("{} {}", "#".repeat(level), collapse_whitespace(text))
        }
        Block::Para(text) => text.trim().to_string(),
        Block::ListItem(level, text) => {
            let indent = "  ".repeat((*level).min(MAX_LIST_LEVEL));
            let body = text.trim().replace('\n', &format!("\n{indent}  "));
            format!("{indent}- {body}")
        }
        Block::Table(rows) => gfm_table(rows),
    }
}

/// Removes trailing all-empty columns and fully-empty rows from a table,
/// returning `None` when nothing is left.
pub(crate) fn tidy_table(mut rows: Vec<Vec<String>>) -> Option<Vec<Vec<String>>> {
    rows.retain(|r| r.iter().any(|c| !c.trim().is_empty()));
    if rows.is_empty() {
        return None;
    }
    let used = rows
        .iter()
        .map(|r| {
            r.iter()
                .rposition(|c| !c.trim().is_empty())
                .map_or(0, |p| p + 1)
        })
        .max()
        .unwrap_or(0);
    for r in &mut rows {
        r.truncate(used);
    }
    Some(rows)
}
