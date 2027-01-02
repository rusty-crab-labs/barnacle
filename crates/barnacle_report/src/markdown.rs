//! Minimal GitHub Flavored Markdown (GFM) AST so PR summaries and step
//! summaries are assembled structurally without ad-hoc string concatenation or
//! cell-escaping bugs.

use std::fmt::Write as _;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Document {
    blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    HtmlComment(String),
    Heading {
        level: u8,
        text: String,
    },
    Paragraph(String),
    /// A GitHub alert: a blockquote GitHub draws with the kind's color, icon,
    /// and title.
    Alert {
        kind: AlertKind,
        text: String,
    },
    Table {
        headers: Vec<&'static str>,
        rows: Vec<Vec<String>>,
    },
    BulletList(Vec<String>),
    Details {
        summary: String,
        body: Vec<Block>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl AlertKind {
    fn tag(self) -> &'static str {
        match self {
            Self::Note => "NOTE",
            Self::Tip => "TIP",
            Self::Important => "IMPORTANT",
            Self::Warning => "WARNING",
            Self::Caution => "CAUTION",
        }
    }
}

impl Document {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, block: Block) {
        if !block.is_empty() {
            self.blocks.push(block);
        }
    }

    pub fn render(&self) -> String {
        let mut out = render_blocks(&self.blocks);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out
    }
}

impl Block {
    fn is_empty(&self) -> bool {
        match self {
            Self::Table { headers, rows } => headers.is_empty() || rows.is_empty(),
            Self::BulletList(items) => items.is_empty(),
            Self::Details { body, .. } => body.iter().all(Self::is_empty),
            Self::Paragraph(text) | Self::Alert { text, .. } => text.trim().is_empty(),
            Self::HtmlComment(_) | Self::Heading { .. } => false,
        }
    }

    fn render(&self) -> String {
        match self {
            Self::HtmlComment(text) => {
                // `--` terminates or corrupts HTML comments in CommonMark.
                let safe = sanitize_single_line(text).replace("--", "- -");
                format!("<!-- {safe} -->")
            }
            Self::Heading { level, text } => {
                let hashes = "#".repeat(usize::from((*level).clamp(1, 6)));
                format!("{hashes} {}", sanitize_single_line(text))
            }
            Self::Paragraph(text) => sanitize_single_line(text),
            Self::Alert { kind, text } => {
                format!("> [!{}]\n> {}", kind.tag(), sanitize_single_line(text))
            }
            Self::Table { headers, rows } => render_table(headers, rows),
            Self::BulletList(items) => items
                .iter()
                .map(|item| format!("- {}", sanitize_single_line(item)))
                .collect::<Vec<_>>()
                .join("\n"),
            Self::Details { summary, body } => {
                let inner = render_blocks(body);
                format!(
                    "<details>\n<summary>{}</summary>\n\n{}\n\n</details>",
                    escape_html_inline(&sanitize_single_line(summary)),
                    inner
                )
            }
        }
    }
}

fn render_blocks(blocks: &[Block]) -> String {
    let visible: Vec<&Block> = blocks.iter().filter(|b| !b.is_empty()).collect();
    let mut out = String::new();
    for (idx, block) in visible.iter().enumerate() {
        if idx > 0 {
            // Keep a leading marker comment adjacent to the main heading while
            // separating all other Markdown blocks with a blank line.
            if idx == 1 && matches!(visible[0], Block::HtmlComment(_)) {
                out.push('\n');
            } else {
                out.push_str("\n\n");
            }
        }
        out.push_str(&block.render());
    }
    out
}

fn render_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let cols = headers.len();
    let mut out = String::new();

    write_table_row(&mut out, headers.iter().map(|h| escape_table_cell(h)));
    out.push('\n');
    write_table_row(&mut out, (0..cols).map(|_| "---".to_owned()));

    for row in rows {
        out.push('\n');
        let cells = (0..cols).map(|i| {
            row.get(i)
                .map(|cell| escape_table_cell(cell))
                .unwrap_or_else(|| "-".to_owned())
        });
        write_table_row(&mut out, cells);
    }
    out
}

fn write_table_row(out: &mut String, cells: impl IntoIterator<Item = String>) {
    out.push('|');
    for cell in cells {
        let _ = write!(out, " {cell} |");
    }
}

fn sanitize_single_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ").trim().to_owned()
}

fn escape_table_cell(text: &str) -> String {
    sanitize_single_line(text).replace('|', "\\|")
}

fn escape_html_inline(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Wraps `text` in a CommonMark code span using a fence longer than any run of
/// backticks inside `text`, preserving embedded backticks verbatim.
pub fn code(text: &str) -> String {
    let clean = sanitize_single_line(text);
    let max_run = longest_backtick_run(&clean);
    let fence = "`".repeat(max_run + 1);
    if clean.is_empty() {
        "` `".to_owned()
    } else if clean.starts_with('`') || clean.ends_with('`') {
        format!("{fence} {clean} {fence}")
    } else {
        format!("{fence}{clean}{fence}")
    }
}

pub fn bold(text: &str) -> String {
    format!("**{}**", sanitize_single_line(text))
}

/// Smaller text, for a value that needs no attention.
pub fn small(text: &str) -> String {
    format!(
        "<sub>{}</sub>",
        escape_html_inline(&sanitize_single_line(text))
    )
}

pub fn italic(text: &str) -> String {
    format!("_{}_", sanitize_single_line(text))
}

pub fn link(label: &str, url: &str) -> String {
    format!("[{}]({})", sanitize_single_line(label), url.trim())
}

fn longest_backtick_run(text: &str) -> usize {
    let mut best = 0usize;
    let mut cur = 0usize;
    for b in text.bytes() {
        if b == b'`' {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_handles_embedded_and_boundary_backticks() {
        assert_eq!(code("plain"), "`plain`");
        assert_eq!(
            code("assertion `left == right` failed"),
            "``assertion `left == right` failed``"
        );
        assert_eq!(code("`edge`"), "`` `edge` ``");
        assert_eq!(code(""), "` `");
    }

    #[test]
    fn small_text_escapes_html() {
        assert_eq!(small("4.0s"), "<sub>4.0s</sub>");
        assert_eq!(small("<b>\n"), "<sub>&lt;b&gt;</sub>");
    }

    #[test]
    fn table_escapes_pipes_and_pads_missing_columns() {
        let mut doc = Document::new();
        doc.push(Block::HtmlComment("barnacle:summary".to_owned()));
        doc.push(Block::Heading {
            level: 2,
            text: "Title".to_owned(),
        });
        doc.push(Block::Table {
            headers: vec!["Job", "Notes"],
            rows: vec![vec!["a | b\nc".to_owned()]],
        });
        doc.push(Block::BulletList(Vec::new()));
        let rendered = doc.render();
        assert_eq!(
            rendered,
            "<!-- barnacle:summary -->\n## Title\n\n| Job | Notes |\n| --- | --- |\n| a \\| b c | - |\n"
        );
    }

    #[test]
    fn html_comment_neutralizes_double_dashes_and_details_escapes_summary() {
        let mut doc = Document::new();
        doc.push(Block::Details {
            summary: "Slowest <5> & steps".to_owned(),
            body: vec![Block::BulletList(vec!["item".to_owned()])],
        });
        doc.push(Block::HtmlComment("bad -- token".to_owned()));
        let out = doc.render();
        assert!(
            out.contains(
                "<summary>Slowest &lt;5&gt; &amp; steps</summary>\n\n- item\n\n</details>"
            )
        );
        assert!(out.contains("<!-- bad - - token -->"));
    }

    #[test]
    fn alert_quotes_one_line_under_its_tag() {
        let alert = |kind| {
            let mut doc = Document::new();
            doc.push(Block::Alert {
                kind,
                text: "two\nlines".to_owned(),
            });
            doc.render()
        };
        for (kind, tag) in [
            (AlertKind::Note, "NOTE"),
            (AlertKind::Tip, "TIP"),
            (AlertKind::Important, "IMPORTANT"),
            (AlertKind::Warning, "WARNING"),
            (AlertKind::Caution, "CAUTION"),
        ] {
            assert_eq!(alert(kind), format!("> [!{tag}]\n> two lines\n"));
        }

        let mut doc = Document::new();
        doc.push(Block::Alert {
            kind: AlertKind::Note,
            text: " ".to_owned(),
        });
        assert_eq!(doc.render(), "\n");
    }
}
