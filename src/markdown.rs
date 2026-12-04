use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_BLOCK_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_block_id() -> u64 {
    NEXT_BLOCK_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAlign {
    None,
    Left,
    Center,
    Right,
}

impl From<Alignment> for TableAlign {
    fn from(value: Alignment) -> Self {
        match value {
            Alignment::None => Self::None,
            Alignment::Left => Self::Left,
            Alignment::Center => Self::Center,
            Alignment::Right => Self::Right,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Bullet,
    Ordered(u64),
    Task(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockKind {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
    },
    CodeBlock {
        lang: String,
        code: String,
    },
    BlockQuote {
        text: String,
    },
    ListItem {
        kind: ListKind,
        indent: usize,
        text: String,
    },
    Table {
        alignments: Vec<TableAlign>,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Image {
        alt: String,
        path: String,
        title: String,
    },
    ThematicBreak,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub id: u64,
    pub kind: BlockKind,
}

impl Block {
    pub fn new(kind: BlockKind) -> Self {
        Self {
            id: next_block_id(),
            kind,
        }
    }

    pub fn paragraph(text: impl Into<String>) -> Self {
        Self::new(BlockKind::Paragraph { text: text.into() })
    }

    pub fn heading(level: u8, text: impl Into<String>) -> Self {
        Self::new(BlockKind::Heading {
            level: level.clamp(1, 6),
            text: text.into(),
        })
    }

    pub fn text_mut(&mut self) -> Option<&mut String> {
        match &mut self.kind {
            BlockKind::Heading { text, .. }
            | BlockKind::Paragraph { text }
            | BlockKind::BlockQuote { text }
            | BlockKind::ListItem { text, .. } => Some(text),
            BlockKind::CodeBlock { code, .. } => Some(code),
            _ => None,
        }
    }

    pub fn searchable_text(&self) -> String {
        match &self.kind {
            BlockKind::Heading { text, .. }
            | BlockKind::Paragraph { text }
            | BlockKind::BlockQuote { text }
            | BlockKind::ListItem { text, .. } => text.clone(),
            BlockKind::CodeBlock { code, .. } => code.clone(),
            BlockKind::Table { headers, rows, .. } => {
                let mut out = headers.join(" ");
                for row in rows {
                    out.push(' ');
                    out.push_str(&row.join(" "));
                }
                out
            }
            BlockKind::Image { alt, path, .. } => format!("{alt} {path}"),
            BlockKind::ThematicBreak => String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEntry {
    pub block_index: usize,
    pub block_id: u64,
    pub level: u8,
    pub title: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DocStats {
    pub words: usize,
    pub chars: usize,
    pub blocks: usize,
    pub reading_minutes: usize,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            blocks: vec![Block::paragraph("")],
        }
    }
}

impl Document {
    pub fn from_markdown(input: &str) -> Self {
        let mut options = Options::empty();
        options.insert(Options::ENABLE_TABLES);
        options.insert(Options::ENABLE_STRIKETHROUGH);
        options.insert(Options::ENABLE_TASKLISTS);

        let parser = Parser::new_ext(input, options);
        let mut blocks: Vec<Block> = Vec::new();

        // Parser state machine
        let mut in_heading: Option<u8> = None;
        let mut in_paragraph = false;
        let mut in_code_block: Option<String> = None;
        let mut quote_depth: usize = 0;
        let mut list_stack: Vec<Option<u64>> = Vec::new(); // Some(next_num) for ordered, None for bullet
        let mut in_list_item = false;
        let mut current_task_checked: Option<bool> = None;
        let mut list_item_emitted = false;

        // Table state
        let mut in_table = false;
        let mut table_alignments: Vec<TableAlign> = Vec::new();
        let mut table_headers: Vec<String> = Vec::new();
        let mut table_rows: Vec<Vec<String>> = Vec::new();
        let mut in_table_head = false;
        let mut current_row: Vec<String> = Vec::new();
        let mut in_table_cell = false;

        // Inline buffer
        let mut buf = String::new();
        let mut link_stack: Vec<(String, String)> = Vec::new(); // (url, title)
        let mut image_stack: Vec<(String, String, String)> = Vec::new(); // (url, title, alt_buf)
        let mut paragraph_sole_image: Option<(String, String, String)> = None; // (alt, url, title)
        let mut paragraph_has_non_image = false;

        let flush_list_item = |blocks: &mut Vec<Block>,
                               buf: &mut String,
                               list_stack: &mut [Option<u64>],
                               current_task_checked: &mut Option<bool>,
                               list_item_emitted: &mut bool| {
            let text = buf.trim_end().to_string();
            buf.clear();
            let indent = list_stack.len().saturating_sub(1);
            let kind = if let Some(checked) = current_task_checked.take() {
                ListKind::Task(checked)
            } else if let Some(slot) = list_stack.last_mut() {
                if let Some(num) = slot {
                    let n = *num;
                    *num += 1;
                    ListKind::Ordered(n)
                } else {
                    ListKind::Bullet
                }
            } else {
                ListKind::Bullet
            };
            blocks.push(Block::new(BlockKind::ListItem { kind, indent, text }));
            *list_item_emitted = true;
        };

        for event in parser {
            match event {
                Event::Start(tag) => match tag {
                    Tag::Heading { level, .. } => {
                        in_heading = Some(heading_level_to_u8(level));
                        buf.clear();
                    }
                    Tag::Paragraph => {
                        if !in_list_item && quote_depth == 0 {
                            in_paragraph = true;
                            buf.clear();
                            paragraph_sole_image = None;
                            paragraph_has_non_image = false;
                        } else if quote_depth > 0 && !buf.is_empty() {
                            buf.push_str("\n\n");
                        }
                    }
                    Tag::BlockQuote(_) => {
                        if quote_depth == 0 {
                            buf.clear();
                        }
                        quote_depth += 1;
                    }
                    Tag::CodeBlock(kind) => {
                        if in_list_item && !buf.is_empty() && !list_item_emitted {
                            flush_list_item(
                                &mut blocks,
                                &mut buf,
                                &mut list_stack,
                                &mut current_task_checked,
                                &mut list_item_emitted,
                            );
                        }
                        let lang = match kind {
                            CodeBlockKind::Fenced(info) => {
                                info.split_whitespace().next().unwrap_or("").to_string()
                            }
                            CodeBlockKind::Indented => String::new(),
                        };
                        in_code_block = Some(lang);
                        buf.clear();
                    }
                    Tag::List(first_num) => {
                        // If a parent list item already accumulated text before a nested list, flush it first.
                        if in_list_item && (!buf.is_empty() || current_task_checked.is_some()) && !list_item_emitted {
                            flush_list_item(
                                &mut blocks,
                                &mut buf,
                                &mut list_stack,
                                &mut current_task_checked,
                                &mut list_item_emitted,
                            );
                        }
                        list_stack.push(first_num);
                    }
                    Tag::Item => {
                        in_list_item = true;
                        list_item_emitted = false;
                        current_task_checked = None;
                        buf.clear();
                    }
                    Tag::Table(aligns) => {
                        in_table = true;
                        table_alignments = aligns.into_iter().map(TableAlign::from).collect();
                        table_headers.clear();
                        table_rows.clear();
                    }
                    Tag::TableHead => {
                        in_table_head = true;
                        current_row.clear();
                    }
                    Tag::TableRow => {
                        current_row.clear();
                    }
                    Tag::TableCell => {
                        in_table_cell = true;
                        buf.clear();
                    }
                    Tag::Emphasis => {
                        paragraph_has_non_image = true;
                        push_inline(&mut buf, &mut image_stack, "*");
                    }
                    Tag::Strong => {
                        paragraph_has_non_image = true;
                        push_inline(&mut buf, &mut image_stack, "**");
                    }
                    Tag::Strikethrough => {
                        paragraph_has_non_image = true;
                        push_inline(&mut buf, &mut image_stack, "~~");
                    }
                    Tag::Link {
                        dest_url, title, ..
                    } => {
                        paragraph_has_non_image = true;
                        push_inline(&mut buf, &mut image_stack, "[");
                        link_stack.push((dest_url.to_string(), title.to_string()));
                    }
                    Tag::Image {
                        dest_url, title, ..
                    } => {
                        image_stack.push((dest_url.to_string(), title.to_string(), String::new()));
                    }
                    _ => {}
                },
                Event::End(tag_end) => match tag_end {
                    TagEnd::Heading(_) => {
                        if let Some(level) = in_heading.take() {
                            blocks.push(Block::heading(level, buf.trim_end()));
                            buf.clear();
                        }
                    }
                    TagEnd::Paragraph => {
                        if in_paragraph {
                            in_paragraph = false;
                            if !paragraph_has_non_image && buf.trim().is_empty() {
                                if let Some((alt, path, title)) = paragraph_sole_image.take() {
                                    blocks.push(Block::new(BlockKind::Image { alt, path, title }));
                                    buf.clear();
                                    continue;
                                }
                            }
                            if let Some((alt, path, title)) = paragraph_sole_image.take() {
                                // Restore inline image if mixed with text
                                let img_md = format_image_md(&alt, &path, &title);
                                buf = format!("{img_md}{buf}");
                            }
                            blocks.push(Block::paragraph(buf.trim_end()));
                            buf.clear();
                        }
                    }
                    TagEnd::BlockQuote(_) => {
                        quote_depth = quote_depth.saturating_sub(1);
                        if quote_depth == 0 {
                            blocks.push(Block::new(BlockKind::BlockQuote {
                                text: buf.trim_end().to_string(),
                            }));
                            buf.clear();
                        }
                    }
                    TagEnd::CodeBlock => {
                        if let Some(lang) = in_code_block.take() {
                            let code = buf.strip_suffix('\n').unwrap_or(&buf).to_string();
                            blocks.push(Block::new(BlockKind::CodeBlock { lang, code }));
                            buf.clear();
                        }
                    }
                    TagEnd::List(_) => {
                        list_stack.pop();
                        if list_stack.is_empty() {
                            in_list_item = false;
                        }
                    }
                    TagEnd::Item => {
                        if !list_item_emitted {
                            flush_list_item(
                                &mut blocks,
                                &mut buf,
                                &mut list_stack,
                                &mut current_task_checked,
                                &mut list_item_emitted,
                            );
                        }
                        in_list_item = !list_stack.is_empty();
                    }
                    TagEnd::Table => {
                        in_table = false;
                        let col_count = table_headers
                            .len()
                            .max(table_alignments.len())
                            .max(table_rows.iter().map(Vec::len).max().unwrap_or(0))
                            .max(1);
                        let mut alignments = std::mem::take(&mut table_alignments);
                        alignments.resize(col_count, TableAlign::None);
                        let mut headers = std::mem::take(&mut table_headers);
                        headers.resize(col_count, String::new());
                        let mut rows = std::mem::take(&mut table_rows);
                        for r in &mut rows {
                            r.resize(col_count, String::new());
                        }
                        blocks.push(Block::new(BlockKind::Table {
                            alignments,
                            headers,
                            rows,
                        }));
                    }
                    TagEnd::TableHead => {
                        in_table_head = false;
                        table_headers = std::mem::take(&mut current_row);
                    }
                    TagEnd::TableRow => {
                        if !in_table_head {
                            table_rows.push(std::mem::take(&mut current_row));
                        }
                    }
                    TagEnd::TableCell => {
                        in_table_cell = false;
                        current_row.push(buf.trim().to_string());
                        buf.clear();
                    }
                    TagEnd::Emphasis => push_inline(&mut buf, &mut image_stack, "*"),
                    TagEnd::Strong => push_inline(&mut buf, &mut image_stack, "**"),
                    TagEnd::Strikethrough => push_inline(&mut buf, &mut image_stack, "~~"),
                    TagEnd::Link => {
                        if let Some((url, title)) = link_stack.pop() {
                            let suffix = if title.is_empty() {
                                format!("]({url})")
                            } else {
                                format!("]({url} \"{title}\")")
                            };
                            push_inline(&mut buf, &mut image_stack, &suffix);
                        }
                    }
                    TagEnd::Image => {
                        if let Some((url, title, alt)) = image_stack.pop() {
                            if in_paragraph
                                && !paragraph_has_non_image
                                && buf.trim().is_empty()
                                && paragraph_sole_image.is_none()
                                && link_stack.is_empty()
                            {
                                paragraph_sole_image = Some((alt, url, title));
                            } else {
                                paragraph_has_non_image = true;
                                let md = format_image_md(&alt, &url, &title);
                                push_inline(&mut buf, &mut image_stack, &md);
                            }
                        }
                    }
                    _ => {}
                },
                Event::Text(text) => {
                    if in_code_block.is_some() {
                        buf.push_str(&text);
                    } else if let Some((_, _, alt_buf)) = image_stack.last_mut() {
                        alt_buf.push_str(&text);
                    } else {
                        if in_paragraph && !text.trim().is_empty() {
                            paragraph_has_non_image = true;
                        }
                        buf.push_str(&text);
                    }
                }
                Event::Code(code) => {
                    paragraph_has_non_image = true;
                    let wrapped = if code.contains('`') {
                        format!("`` {code} ``")
                    } else {
                        format!("`{code}`")
                    };
                    push_inline(&mut buf, &mut image_stack, &wrapped);
                }
                Event::SoftBreak => {
                    if in_table_cell {
                        buf.push(' ');
                    } else if in_code_block.is_some() {
                        buf.push('\n');
                    } else {
                        buf.push('\n');
                    }
                }
                Event::HardBreak => {
                    if in_table_cell {
                        buf.push(' ');
                    } else {
                        buf.push('\n');
                    }
                }
                Event::Rule => {
                    blocks.push(Block::new(BlockKind::ThematicBreak));
                }
                Event::TaskListMarker(checked) => {
                    current_task_checked = Some(checked);
                }
                Event::Html(html) | Event::InlineHtml(html) => {
                    // Preserve raw HTML safely as plain text in code/paragraph without ever executing it.
                    let trimmed = html.trim();
                    if !trimmed.is_empty() {
                        if in_paragraph || in_list_item || quote_depth > 0 || in_table_cell || in_heading.is_some() {
                            paragraph_has_non_image = true;
                            buf.push_str(trimmed);
                        } else {
                            blocks.push(Block::paragraph(trimmed));
                        }
                    }
                }
                _ => {}
            }
        }

        if blocks.is_empty() {
            blocks.push(Block::paragraph(""));
        }

        let _ = in_table;
        Self { blocks }
    }

    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        for (idx, block) in self.blocks.iter().enumerate() {
            if idx > 0 {
                let prev = &self.blocks[idx - 1];
                let compact_list = matches!(
                    (&prev.kind, &block.kind),
                    (BlockKind::ListItem { .. }, BlockKind::ListItem { .. })
                );
                if compact_list {
                    out.push('\n');
                } else {
                    out.push_str("\n\n");
                }
            }

            match &block.kind {
                BlockKind::Heading { level, text } => {
                    let hashes = "#".repeat((*level).clamp(1, 6) as usize);
                    out.push_str(&hashes);
                    out.push(' ');
                    out.push_str(text);
                }
                BlockKind::Paragraph { text } => {
                    out.push_str(text);
                }
                BlockKind::CodeBlock { lang, code } => {
                    let fence = if code.contains("```") { "````" } else { "```" };
                    out.push_str(fence);
                    out.push_str(lang.trim());
                    out.push('\n');
                    out.push_str(code);
                    if !code.ends_with('\n') && !code.is_empty() {
                        out.push('\n');
                    } else if code.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(fence);
                }
                BlockKind::BlockQuote { text } => {
                    for (line_idx, line) in text.split('\n').enumerate() {
                        if line_idx > 0 {
                            out.push('\n');
                        }
                        if line.is_empty() {
                            out.push('>');
                        } else {
                            out.push_str("> ");
                            out.push_str(line);
                        }
                    }
                }
                BlockKind::ListItem { kind, indent, text } => {
                    for _ in 0..*indent {
                        out.push_str("  ");
                    }
                    match kind {
                        ListKind::Bullet => out.push_str("- "),
                        ListKind::Ordered(n) => {
                            out.push_str(&n.to_string());
                            out.push_str(". ");
                        }
                        ListKind::Task(checked) => {
                            if *checked {
                                out.push_str("- [x] ");
                            } else {
                                out.push_str("- [ ] ");
                            }
                        }
                    }
                    out.push_str(text);
                }
                BlockKind::Table {
                    alignments,
                    headers,
                    rows,
                } => {
                    let cols = headers.len().max(1);
                    out.push('|');
                    for c in 0..cols {
                        let cell = headers.get(c).map(String::as_str).unwrap_or("");
                        out.push(' ');
                        out.push_str(&escape_table_cell(cell));
                        out.push_str(" |");
                    }
                    out.push('\n');
                    out.push('|');
                    for c in 0..cols {
                        let sep = match alignments.get(c).copied().unwrap_or(TableAlign::None) {
                            TableAlign::None => " --- ",
                            TableAlign::Left => " :--- ",
                            TableAlign::Center => " :---: ",
                            TableAlign::Right => " ---: ",
                        };
                        out.push_str(sep);
                        out.push('|');
                    }
                    for row in rows {
                        out.push('\n');
                        out.push('|');
                        for c in 0..cols {
                            let cell = row.get(c).map(String::as_str).unwrap_or("");
                            out.push(' ');
                            out.push_str(&escape_table_cell(cell));
                            out.push_str(" |");
                        }
                    }
                }
                BlockKind::Image { alt, path, title } => {
                    out.push_str(&format_image_md(alt, path, title));
                }
                BlockKind::ThematicBreak => {
                    out.push_str("---");
                }
            }
        }
        out.push('\n');
        out
    }

    pub fn outline(&self) -> Vec<OutlineEntry> {
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(idx, block)| match &block.kind {
                BlockKind::Heading { level, text } => Some(OutlineEntry {
                    block_index: idx,
                    block_id: block.id,
                    level: *level,
                    title: strip_inline_syntax(text),
                }),
                _ => None,
            })
            .collect()
    }

    pub fn stats(&self) -> DocStats {
        let mut words = 0usize;
        let mut chars = 0usize;
        for block in &self.blocks {
            let s = block.searchable_text();
            words += s.split_whitespace().count();
            chars += s.chars().count();
        }
        let reading_minutes = if words == 0 {
            0
        } else {
            words.div_ceil(220)
        };
        DocStats {
            words,
            chars,
            blocks: self.blocks.len(),
            reading_minutes,
        }
    }
}

fn push_inline(buf: &mut String, image_stack: &mut [(String, String, String)], s: &str) {
    if let Some((_, _, alt_buf)) = image_stack.last_mut() {
        alt_buf.push_str(s);
    } else {
        buf.push_str(s);
    }
}

fn format_image_md(alt: &str, path: &str, title: &str) -> String {
    if title.is_empty() {
        format!("![{alt}]({path})")
    } else {
        format!("![{alt}]({path} \"{title}\")")
    }
}

fn escape_table_cell(cell: &str) -> String {
    cell.replace('|', "\\|").replace('\n', " ")
}

fn heading_level_to_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Checks if a paragraph's live text starts with a Typora-style block trigger
/// (e.g. `# `, `- `, `1. `, `- [ ] `, `> `, ```` ```rust ````, `---`).
/// Returns `Some(new_kind)` if it should transform immediately.
pub fn try_typora_block_transform(text: &str) -> Option<BlockKind> {
    // Headings: `# ` through `###### `
    let trimmed_start = text.trim_start_matches('#');
    let hashes = text.len() - trimmed_start.len();
    if (1..=6).contains(&hashes) && trimmed_start.starts_with(' ') {
        return Some(BlockKind::Heading {
            level: hashes as u8,
            text: trimmed_start[1..].to_string(),
        });
    }

    // Task checkboxes: `- [ ] `, `- [x] `, `[ ] `, `[x] `
    for (prefix, checked) in [
        ("- [ ] ", false),
        ("- [x] ", true),
        ("- [X] ", true),
        ("* [ ] ", false),
        ("* [x] ", true),
        ("[ ] ", false),
        ("[x] ", true),
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return Some(BlockKind::ListItem {
                kind: ListKind::Task(checked),
                indent: 0,
                text: rest.to_string(),
            });
        }
    }

    // Bullet list: `- ` or `* `
    if let Some(rest) = text.strip_prefix("- ").or_else(|| text.strip_prefix("* ")) {
        return Some(BlockKind::ListItem {
            kind: ListKind::Bullet,
            indent: 0,
            text: rest.to_string(),
        });
    }

    // Ordered list: `1. `
    if let Some(dot_pos) = text.find(". ") {
        if dot_pos > 0 && dot_pos <= 4 {
            let num_part = &text[..dot_pos];
            if let Ok(n) = num_part.parse::<u64>() {
                return Some(BlockKind::ListItem {
                    kind: ListKind::Ordered(n),
                    indent: 0,
                    text: text[dot_pos + 2..].to_string(),
                });
            }
        }
    }

    // Blockquote: `> `
    if let Some(rest) = text.strip_prefix("> ") {
        return Some(BlockKind::BlockQuote {
            text: rest.to_string(),
        });
    }

    // Code block trigger when user types ```lang and space or newline
    if let Some(after) = text.strip_prefix("```") {
        if let Some(nl) = after.find('\n') {
            let lang = after[..nl].trim().to_string();
            let code = after[nl + 1..].to_string();
            return Some(BlockKind::CodeBlock { lang, code });
        }
    }

    // Thematic break: `---` + space or newline
    if text == "--- " || text == "*** " || text == "___ " {
        return Some(BlockKind::ThematicBreak);
    }

    // Standalone image syntax: `![alt](path)` when complete and closed
    let trimmed = text.trim();
    if trimmed.starts_with("![") && trimmed.ends_with(')') {
        if let Some(mid) = trimmed.find("](") {
            let alt = &trimmed[2..mid];
            let path = &trimmed[mid + 2..trimmed.len() - 1];
            if !path.is_empty() && !path.contains(char::is_whitespace) {
                return Some(BlockKind::Image {
                    alt: alt.to_string(),
                    path: path.to_string(),
                    title: String::new(),
                });
            }
        }
    }

    None
}

/// Checks for Enter-triggered block transforms (like `---`, ```` ```lang ````, or `| a | b |`).
pub fn try_enter_block_transform(text: &str) -> Option<BlockKind> {
    let trimmed = text.trim();
    if trimmed == "---" || trimmed == "***" || trimmed == "___" {
        return Some(BlockKind::ThematicBreak);
    }
    if let Some(lang) = trimmed.strip_prefix("```") {
        if !lang.contains('`') {
            return Some(BlockKind::CodeBlock {
                lang: lang.trim().to_string(),
                code: String::new(),
            });
        }
    }
    if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 3 {
        let cells: Vec<String> = trimmed[1..trimmed.len() - 1]
            .split('|')
            .map(|c| c.trim().to_string())
            .collect();
        if cells.len() >= 2 {
            let cols = cells.len();
            return Some(BlockKind::Table {
                alignments: vec![TableAlign::None; cols],
                headers: cells,
                rows: vec![vec![String::new(); cols]],
            });
        }
    }
    None
}

/// Style flags for inline Markdown spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strikethrough: bool,
    pub link: Option<String>,
    pub is_syntax: bool,
}

impl Default for InlineStyle {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            code: false,
            strikethrough: false,
            link: None,
            is_syntax: false,
        }
    }
}

/// A contiguous byte range in the source text with its inline style.
/// Concatenating all spans covers the exact input string 1:1 (critical for `egui::TextEdit` layouters!).
/// For non-focused WYSIWYG rendering, spans with `style.is_syntax == true` are simply skipped!
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSpan {
    pub start: usize,
    pub end: usize,
    pub style: InlineStyle,
}

pub fn parse_inline_spans(text: &str) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    parse_inline_spans_inner(text, 0, &InlineStyle::default(), 0, &mut spans);
    spans
}

fn parse_inline_spans_inner(
    text: &str,
    base_offset: usize,
    base_style: &InlineStyle,
    depth: u8,
    spans: &mut Vec<InlineSpan>,
) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    let push_plain = |spans: &mut Vec<InlineSpan>, start: usize, end: usize| {
        if start < end {
            if let Some(last) = spans.last_mut() {
                if last.style == *base_style && last.end == start {
                    last.end = end;
                    return;
                }
            }
            spans.push(InlineSpan {
                start,
                end,
                style: base_style.clone(),
            });
        }
    };

    let push_nested = |spans: &mut Vec<InlineSpan>,
                       slice: &str,
                       offset: usize,
                       inner_style: InlineStyle| {
        if slice.is_empty() {
            return;
        }
        if depth < 4 {
            parse_inline_spans_inner(slice, offset, &inner_style, depth + 1, spans);
        } else {
            spans.push(InlineSpan {
                start: offset,
                end: offset + slice.len(),
                style: inner_style,
            });
        }
    };

    while i < len {
        // 1. Inline code: `...` (no nested markdown inside code spans)
        if bytes[i] == b'`' {
            let tick_start = i;
            let mut ticks = 0;
            while i + ticks < len && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            let content_start = i + ticks;
            if let Some(rel_end) = find_closing_ticks(&text[content_start..], ticks) {
                let content_end = content_start + rel_end;
                let close_end = content_end + ticks;
                let mut syn = base_style.clone();
                syn.code = true;
                syn.is_syntax = true;
                let mut content = base_style.clone();
                content.code = true;
                content.is_syntax = false;

                spans.push(InlineSpan {
                    start: base_offset + tick_start,
                    end: base_offset + content_start,
                    style: syn.clone(),
                });
                if content_start < content_end {
                    spans.push(InlineSpan {
                        start: base_offset + content_start,
                        end: base_offset + content_end,
                        style: content,
                    });
                }
                spans.push(InlineSpan {
                    start: base_offset + content_end,
                    end: base_offset + close_end,
                    style: syn,
                });
                i = close_end;
                continue;
            }
        }

        // 2. Link: [label](url)
        if bytes[i] == b'[' {
            if let Some((label_end, url_start, url_end)) = parse_link_at(text, i) {
                let url = text[url_start..url_end].trim().to_string();
                let mut syn = base_style.clone();
                syn.is_syntax = true;
                let mut inner = base_style.clone();
                inner.link = Some(url);
                inner.is_syntax = false;

                spans.push(InlineSpan {
                    start: base_offset + i,
                    end: base_offset + i + 1,
                    style: syn.clone(),
                });
                push_nested(spans, &text[i + 1..label_end], base_offset + i + 1, inner);
                spans.push(InlineSpan {
                    start: base_offset + label_end,
                    end: base_offset + url_end + 1,
                    style: syn,
                });
                i = url_end + 1;
                continue;
            }
        }

        // 3. Bold + Italic: ***...***
        if text[i..].starts_with("***") {
            if let Some(rel_end) = find_closing_delim(&text[i + 3..], "***") {
                let content_start = i + 3;
                let content_end = content_start + rel_end;
                let mut syn = base_style.clone();
                syn.bold = true;
                syn.italic = true;
                syn.is_syntax = true;
                let mut inner = base_style.clone();
                inner.bold = true;
                inner.italic = true;
                inner.is_syntax = false;

                spans.push(InlineSpan {
                    start: base_offset + i,
                    end: base_offset + content_start,
                    style: syn.clone(),
                });
                push_nested(
                    spans,
                    &text[content_start..content_end],
                    base_offset + content_start,
                    inner,
                );
                spans.push(InlineSpan {
                    start: base_offset + content_end,
                    end: base_offset + content_end + 3,
                    style: syn,
                });
                i = content_end + 3;
                continue;
            }
        }

        // 4. Bold: **...** or __...__
        if text[i..].starts_with("**") || text[i..].starts_with("__") {
            let delim = &text[i..i + 2];
            if let Some(rel_end) = find_closing_delim(&text[i + 2..], delim) {
                let content_start = i + 2;
                let content_end = content_start + rel_end;
                let mut syn = base_style.clone();
                syn.bold = true;
                syn.is_syntax = true;
                let mut inner = base_style.clone();
                inner.bold = true;
                inner.is_syntax = false;

                spans.push(InlineSpan {
                    start: base_offset + i,
                    end: base_offset + content_start,
                    style: syn.clone(),
                });
                push_nested(
                    spans,
                    &text[content_start..content_end],
                    base_offset + content_start,
                    inner,
                );
                spans.push(InlineSpan {
                    start: base_offset + content_end,
                    end: base_offset + content_end + 2,
                    style: syn,
                });
                i = content_end + 2;
                continue;
            }
        }

        // 5. Strikethrough: ~~...~~
        if text[i..].starts_with("~~") {
            if let Some(rel_end) = find_closing_delim(&text[i + 2..], "~~") {
                let content_start = i + 2;
                let content_end = content_start + rel_end;
                let mut syn = base_style.clone();
                syn.strikethrough = true;
                syn.is_syntax = true;
                let mut inner = base_style.clone();
                inner.strikethrough = true;
                inner.is_syntax = false;

                spans.push(InlineSpan {
                    start: base_offset + i,
                    end: base_offset + content_start,
                    style: syn.clone(),
                });
                push_nested(
                    spans,
                    &text[content_start..content_end],
                    base_offset + content_start,
                    inner,
                );
                spans.push(InlineSpan {
                    start: base_offset + content_end,
                    end: base_offset + content_end + 2,
                    style: syn,
                });
                i = content_end + 2;
                continue;
            }
        }

        // 6. Italic: *...* or _..._ (avoid breaking snake_case words)
        if bytes[i] == b'*' || (bytes[i] == b'_' && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()))
        {
            if let Some(rel_end) = find_closing_single(&text[i + 1..], bytes[i]) {
                let content_start = i + 1;
                let content_end = content_start + rel_end;
                let after = content_end + 1;
                let valid_underscore = bytes[i] != b'_'
                    || after >= len
                    || !bytes[after].is_ascii_alphanumeric();
                if valid_underscore && content_start < content_end {
                    let mut syn = base_style.clone();
                    syn.italic = true;
                    syn.is_syntax = true;
                    let mut inner = base_style.clone();
                    inner.italic = true;
                    inner.is_syntax = false;

                    spans.push(InlineSpan {
                        start: base_offset + i,
                        end: base_offset + content_start,
                        style: syn.clone(),
                    });
                    push_nested(
                        spans,
                        &text[content_start..content_end],
                        base_offset + content_start,
                        inner,
                    );
                    spans.push(InlineSpan {
                        start: base_offset + content_end,
                        end: base_offset + after,
                        style: syn,
                    });
                    i = after;
                    continue;
                }
            }
        }

        // Advance one UTF-8 char as plain text
        let ch_len = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        push_plain(spans, base_offset + i, base_offset + i + ch_len);
        i += ch_len;
    }
}

pub fn strip_inline_syntax(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for span in parse_inline_spans(text) {
        if !span.style.is_syntax {
            out.push_str(&text[span.start..span.end]);
        }
    }
    out
}

fn find_closing_ticks(s: &str, ticks: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            let mut count = 0;
            while i < bytes.len() && bytes[i] == b'`' {
                count += 1;
                i += 1;
            }
            if count == ticks {
                return Some(start);
            }
        } else {
            i += 1;
        }
    }
    None
}

fn find_closing_delim(s: &str, delim: &str) -> Option<usize> {
    if s.starts_with(char::is_whitespace) || s.is_empty() {
        return None;
    }
    let pos = s.find(delim)?;
    if pos == 0 {
        return None;
    }
    if s[..pos].ends_with(char::is_whitespace) {
        return None;
    }
    Some(pos)
}

fn find_closing_single(s: &str, ch: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes[0].is_ascii_whitespace() || bytes[0] == ch {
        return None;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if b == ch && idx > 0 && !bytes[idx - 1].is_ascii_whitespace() {
            // Do not match if immediately followed by the same char (belongs to ** or __)
            if idx + 1 < bytes.len() && bytes[idx + 1] == ch {
                continue;
            }
            return Some(idx);
        }
        if b == b'\n' {
            return None;
        }
    }
    None
}

fn parse_link_at(text: &str, start: usize) -> Option<(usize, usize, usize)> {
    let rest = &text[start + 1..];
    let close_bracket = rest.find(']')?;
    let label_end = start + 1 + close_bracket;
    if !text[label_end + 1..].starts_with('(') {
        return None;
    }
    let url_start = label_end + 2;
    let url_rest = &text[url_start..];
    let mut depth = 0usize;
    for (idx, ch) in url_rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return Some((label_end, url_start, url_start + idx));
                }
                depth -= 1;
            }
            '\n' => return None,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_gfm_document() {
        let md = "# Hello Vellum\n\nThis is **bold**, *italic*, `code`, ~~strike~~, and [link](https://example.com).\n\n- [x] Done task\n- [ ] Open task\n\n> A thoughtful quote\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n| Name | Speed |\n| :--- | ---: |\n| Vellum | Fast |\n\n---\n";
        let doc = Document::from_markdown(md);
        assert!(matches!(doc.blocks[0].kind, BlockKind::Heading { level: 1, .. }));
        assert!(matches!(doc.blocks[1].kind, BlockKind::Paragraph { .. }));
        assert!(matches!(
            doc.blocks[2].kind,
            BlockKind::ListItem {
                kind: ListKind::Task(true),
                ..
            }
        ));
        assert!(matches!(
            doc.blocks[3].kind,
            BlockKind::ListItem {
                kind: ListKind::Task(false),
                ..
            }
        ));
        assert!(matches!(doc.blocks[4].kind, BlockKind::BlockQuote { .. }));
        assert!(matches!(doc.blocks[5].kind, BlockKind::CodeBlock { .. }));
        assert!(matches!(doc.blocks[6].kind, BlockKind::Table { .. }));
        assert!(matches!(doc.blocks[7].kind, BlockKind::ThematicBreak));

        let serialized = doc.to_markdown();
        let reparsed = Document::from_markdown(&serialized);
        assert_eq!(doc.blocks.len(), reparsed.blocks.len());
    }

    #[test]
    fn inline_spans_cover_entire_string() {
        let s = "Hello **bold** and *italic* and `code` and [Rust](https://rust-lang.org)!";
        let spans = parse_inline_spans(s);
        let reconstructed: String = spans.iter().map(|sp| &s[sp.start..sp.end]).collect();
        assert_eq!(reconstructed, s);
        assert_eq!(
            strip_inline_syntax(s),
            "Hello bold and italic and code and Rust!"
        );
    }

    #[test]
    fn typora_shortcuts_transform_blocks() {
        assert_eq!(
            try_typora_block_transform("## Heading"),
            Some(BlockKind::Heading {
                level: 2,
                text: "Heading".into()
            })
        );
        assert_eq!(
            try_typora_block_transform("- [ ] Buy milk"),
            Some(BlockKind::ListItem {
                kind: ListKind::Task(false),
                indent: 0,
                text: "Buy milk".into()
            })
        );
        assert_eq!(
            try_enter_block_transform("---"),
            Some(BlockKind::ThematicBreak)
        );
        assert_eq!(
            try_enter_block_transform("```rust"),
            Some(BlockKind::CodeBlock {
                lang: "rust".into(),
                code: String::new()
            })
        );
    }

    #[test]
    fn outline_extracts_headings() {
        let doc = Document::from_markdown("# Title\n\nBody\n\n## **Section** One\n");
        let outline = doc.outline();
        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].level, 1);
        assert_eq!(outline[0].title, "Title");
        assert_eq!(outline[1].level, 2);
        assert_eq!(outline[1].title, "Section One");
    }
}
