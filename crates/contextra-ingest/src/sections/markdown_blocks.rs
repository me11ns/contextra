//! Markdown-Blockparser ohne Fremdabhängigkeit für den Chunker (`SPEC C-11.7`).
//!
//! Jeder Block ist ein Ausschnitt der Eingabe in ganzen Zeilen. Der Chunker braucht nur
//! die Art und diesen Ausschnitt, deshalb wird kein Blockinhalt kopiert.

/// Klassifikation von geparsten Markdown-Blöcken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedBlockKind {
    YamlFrontMatter,
    Heading { level: u8, text: String },
    FencedCode,
    IndentedCode,
    Table,
    List,
    Blockquote,
    HtmlBlock,
    Note,
    ThematicBreak,
    Paragraph,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMarkdownBlock<'a> {
    pub kind: ParsedBlockKind,
    pub text: &'a str,
}

#[derive(Clone, Copy)]
struct Line<'a> {
    content: &'a str,
    start: usize,
}

/// Zerlegt einen Markdown-Text in Blöcke.
pub fn parse_markdown_blocks(full_text: &str) -> Vec<ParsedMarkdownBlock<'_>> {
    let mut start = 0usize;
    let lines: Vec<Line<'_>> = full_text
        .split('\n')
        .map(|content| {
            let line = Line { content, start };
            start = start.saturating_add(content.len()).saturating_add(1);
            line
        })
        .collect();

    let mut blocks = Vec::new();
    let mut i = 0usize;
    while let Some(&line) = lines.get(i) {
        if line.content.trim().is_empty() {
            i = i.saturating_add(1);
            continue;
        }
        let (kind, next) = classify(&lines, i, line.content);
        let end = lines
            .get(next.saturating_sub(1))
            .map_or(full_text.len(), |last| last.start + last.content.len());
        blocks.push(ParsedMarkdownBlock {
            kind,
            text: full_text.get(line.start..end).unwrap_or(""),
        });
        i = next;
    }
    blocks
}

/// Art des Blocks ab der nicht leeren Zeile `i` und Index der ersten Zeile danach.
/// Die Reihenfolge der Prüfungen ist Teil des Ergebnisses.
fn classify(lines: &[Line<'_>], i: usize, first: &str) -> (ParsedBlockKind, usize) {
    use ParsedBlockKind as Kind;
    let trimmed = first.trim();
    let one = i.saturating_add(1);

    if i == 0 {
        if let Some(next) = yaml_front_matter_end(lines) {
            return (Kind::YamlFrontMatter, next);
        }
    }
    if let Some(next) = fenced_code_end(lines, i, first) {
        return (Kind::FencedCode, next);
    }
    if let Some((level, text)) = parse_atx_heading(first) {
        let text = text.to_string();
        return (Kind::Heading { level, text }, one);
    }
    if let Some(level) = setext_level(lines.get(one), trimmed) {
        let text = trimmed.to_string();
        return (Kind::Heading { level, text }, i.saturating_add(2));
    }
    if is_table_row(first)
        && lines
            .get(one)
            .is_some_and(|l| is_table_delimiter_row(l.content))
    {
        let next = skip_while(lines, i.saturating_add(2), is_table_row);
        return (Kind::Table, next);
    }
    if (trimmed.starts_with("[^") || trimmed.starts_with("[note")) && trimmed.contains("]: ") {
        let next = skip_while(lines, one, |l| l.starts_with("  ") || l.starts_with('\t'));
        return (Kind::Note, next);
    }
    if is_thematic_break(trimmed) {
        return (Kind::ThematicBreak, one);
    }
    if trimmed.starts_with('>') {
        let next = skip_while(lines, one, |l| l.trim().starts_with('>'));
        return (Kind::Blockquote, next);
    }
    if is_list_item_start(first) {
        let next = skip_while(lines, one, |l| is_list_item_start(l) || l.starts_with("  "));
        return (Kind::List, next);
    }
    if is_indented_code(first) {
        let next = skip_while(lines, one, |l| is_indented_code(l) || l.trim().is_empty());
        return (Kind::IndentedCode, next);
    }
    if trimmed.starts_with('<') && (trimmed.ends_with('>') || trimmed.starts_with("<!--")) {
        let next = skip_while(lines, one, |l| !l.trim().is_empty());
        return (Kind::HtmlBlock, next);
    }
    let next = skip_while(lines, one, |l| !interrupts_paragraph(l));
    (Kind::Paragraph, next)
}

fn skip_while(lines: &[Line<'_>], mut i: usize, belongs: impl Fn(&str) -> bool) -> usize {
    while lines.get(i).is_some_and(|line| belongs(line.content)) {
        i = i.saturating_add(1);
    }
    i
}

fn interrupts_paragraph(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty()
        || trimmed.starts_with("```")
        || trimmed.starts_with("~~~")
        || is_table_row(line)
        || parse_atx_heading(line).is_some()
        || is_thematic_break(trimmed)
        || is_list_item_start(line)
}

fn yaml_front_matter_end(lines: &[Line<'_>]) -> Option<usize> {
    if lines.first()?.content.trim() != "---" {
        return None;
    }
    // Ein Dokument darf auch mit einer Trennlinie beginnen; dann ist nichts Metadaten.
    if !lines.get(1).is_some_and(|line| is_yaml_key(line.content)) {
        return None;
    }

    for (i, line) in lines.iter().enumerate().skip(1) {
        let t = line.content.trim();
        if t == "---" || t == "..." {
            return Some(i.saturating_add(1));
        }
        let yaml = t.is_empty()
            || line.content.starts_with([' ', '\t', '-', '#'])
            || is_yaml_key(line.content);
        if !yaml {
            return None;
        }
    }
    None
}

/// `schlüssel:` am Zeilenanfang.
fn is_yaml_key(line: &str) -> bool {
    line.trim_end().split_once(':').is_some_and(|(key, value)| {
        !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '"' | '\''))
            && (value.is_empty() || value.starts_with(' '))
    })
}

/// Ein nicht geschlossener Zaun reicht bis zum Textende.
fn fenced_code_end(lines: &[Line<'_>], start: usize, first: &str) -> Option<usize> {
    let trimmed = first.trim_start();
    if first.len().saturating_sub(trimmed.len()) > 3 {
        return None;
    }
    let fence_char = if trimmed.starts_with("```") {
        '`'
    } else if trimmed.starts_with("~~~") {
        '~'
    } else {
        return None;
    };
    let fence_len = trimmed.chars().take_while(|&c| c == fence_char).count();

    for (i, line) in lines.iter().enumerate().skip(start.saturating_add(1)) {
        let cur = line.content.trim();
        let len = cur.chars().take_while(|&c| c == fence_char).count();
        if len >= fence_len && cur.get(len..).unwrap_or("").trim().is_empty() {
            return Some(i.saturating_add(1));
        }
    }
    Some(lines.len())
}

fn parse_atx_heading(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    if line.len().saturating_sub(trimmed.len()) > 3 {
        return None;
    }
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = trimmed.get(hashes..).unwrap_or("");
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }

    let title = rest.trim();
    // Eine schließende `#`-Folge zählt nur nach Leerraum; `C#` behält sein Zeichen.
    let stripped = title.trim_end_matches('#');
    let text = if stripped.is_empty() || stripped.ends_with([' ', '\t']) {
        stripped.trim_end()
    } else {
        title
    };
    Some((u8::try_from(hashes).unwrap_or(1), text))
}

fn setext_level(underline: Option<&Line<'_>>, title: &str) -> Option<u8> {
    let underline = underline?.content.trim();
    if title.starts_with('#') || underline.len() < 2 {
        return None;
    }
    if underline.chars().all(|c| c == '=') {
        Some(1)
    } else if underline.chars().all(|c| c == '-') {
        Some(2)
    } else {
        None
    }
}

fn is_table_row(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') || (t.ends_with('|') && t.contains('|'))
}

fn is_table_delimiter_row(line: &str) -> bool {
    let t = line.trim();
    (t.contains("---") || t.contains("-|-")) && t.contains('|')
}

fn is_thematic_break(line: &str) -> bool {
    let t = line.trim();
    let mut marks = t.chars().filter(|c| !c.is_whitespace());
    let Some(first @ ('-' | '*' | '_')) = marks.next() else {
        return false;
    };
    let mut count = 1usize;
    for c in marks {
        if c != first {
            return false;
        }
        count = count.saturating_add(1);
    }
    count >= 3
}

fn is_list_item_start(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
        return true;
    }
    trimmed
        .split_once(". ")
        .is_some_and(|(number, _)| number.chars().all(|c| c.is_ascii_digit()))
}

fn is_indented_code(line: &str) -> bool {
    line.starts_with("    ") || line.starts_with('\t')
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_markdown_atx_heading_span() {
        let input = "# Title\n\nParagraph text here.";
        let blocks = parse_markdown_blocks(input);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "# Title");
        assert_eq!(blocks[1].text, "Paragraph text here.");
    }

    #[test]
    fn test_heading_in_fenced_code_is_not_heading() {
        let input = "```rust\n# Not a heading\n```";
        let blocks = parse_markdown_blocks(input);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks.first().unwrap().kind, ParsedBlockKind::FencedCode);
    }
}
