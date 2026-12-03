//! Tables in Claude's answers. Claude writes them as Markdown: rows of `| a | b |`, with a row of
//! `|---|---|` under the first one. This finds them, so that they can be drawn as tables.

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    Table(Table),
}

/// The cells of a row: `| a | b |` gives `a`, `b`. `\|` is a plain bar inside a cell.
fn cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = line.strip_suffix('|').filter(|rest| !rest.ends_with('\\')).unwrap_or(line);
    let mut out = vec![String::new()];
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                out.last_mut().expect("never empty").push('|');
            }
            '|' => out.push(String::new()),
            c => out.last_mut().expect("never empty").push(c),
        }
    }
    out.into_iter().map(|cell| cell.trim().to_string()).collect()
}

/// The row under a header: every cell is dashes, with an optional colon at either end.
fn is_rule(line: &str) -> bool {
    line.contains('-') && line.contains('|') && cells(line).iter().all(|c| !c.is_empty() && c.trim_matches(':').chars().all(|d| d == '-') && c.contains('-'))
}

/// A cell as plain text: without the marks for bold and code.
pub fn plain(cell: &str) -> String {
    cell.replace("**", "").replace('`', "")
}

/// A text as its plain parts and its tables, in order. Rows inside a code block are text.
pub fn parts(text: &str) -> Vec<Part> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<Part> = Vec::new();
    let mut plain_lines: Vec<&str> = Vec::new();
    let mut fenced = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        let starts_table = !fenced && line.contains('|') && i + 1 < lines.len() && is_rule(lines[i + 1]) && cells(line).len() == cells(lines[i + 1]).len();
        if !starts_table {
            plain_lines.push(line);
            i += 1;
            continue;
        }
        let header = cells(line);
        let mut rows = Vec::new();
        i += 2;
        while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
            let mut row = cells(lines[i]);
            row.resize(header.len(), String::new());
            rows.push(row);
            i += 1;
        }
        if !plain_lines.is_empty() {
            out.push(Part::Text(plain_lines.join("\n")));
            plain_lines.clear();
        }
        out.push(Part::Table(Table { header, rows }));
    }
    if !plain_lines.is_empty() {
        out.push(Part::Text(plain_lines.join("\n")));
    }
    out
}

pub fn has_table(text: &str) -> bool {
    parts(text).iter().any(|p| matches!(p, Part::Table(_)))
}

impl Table {
    /// The table as lines of equal-width columns, for a place that can only show fixed-width text.
    pub fn drawn(&self) -> String {
        let all: Vec<Vec<String>> = std::iter::once(&self.header).chain(self.rows.iter()).map(|row| row.iter().map(|c| plain(c)).collect()).collect();
        let width = |col: usize| all.iter().map(|row| row.get(col).map_or(0, |c| c.chars().count())).max().unwrap_or(0);
        let widths: Vec<usize> = (0..self.header.len()).map(width).collect();
        let line = |row: &Vec<String>| {
            let cells: Vec<String> = widths.iter().enumerate().map(|(i, w)| format!("{:<w$}", row.get(i).map_or("", String::as_str), w = *w)).collect();
            cells.join(" │ ").trim_end().to_string()
        };
        let rule = widths.iter().map(|w| "─".repeat(*w)).collect::<Vec<_>>().join("─┼─");
        let mut out = vec![line(&all[0]), rule];
        out.extend(all[1..].iter().map(line));
        out.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = "Here they are:\n\n| Fruit | Colour | Season |\n|-------|:------:|-------:|\n| Apple | Red, **green** or yellow | Late summer |\n| Plum  | `Purple` | Mid summer |\n\nThat is all.";

    #[test]
    fn a_table_between_text() {
        let found = parts(ANSWER);
        assert_eq!(found.len(), 3);
        assert_eq!(found[0], Part::Text("Here they are:\n".into()));
        let Part::Table(table) = &found[1] else { panic!("no table") };
        assert_eq!(table.header, ["Fruit", "Colour", "Season"]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0][1], "Red, **green** or yellow");
        assert_eq!(found[2], Part::Text("\nThat is all.".into()));
        assert!(has_table(ANSWER));
    }

    #[test]
    fn drawn_with_columns_of_equal_width() {
        let Part::Table(table) = &parts(ANSWER)[1] else { panic!("no table") };
        assert_eq!(
            table.drawn(),
            "Fruit │ Colour               │ Season\n──────┼──────────────────────┼────────────\nApple │ Red, green or yellow │ Late summer\nPlum  │ Purple               │ Mid summer"
        );
    }

    #[test]
    fn what_is_not_a_table() {
        // A bar in a sentence, a row without the rule under it, and rows inside a code block.
        for text in ["a | b", "| a | b |\n| c | d |", "```\n| a | b |\n|---|---|\n| c | d |\n```", "no bars at all\n---\nline"] {
            assert!(!has_table(text), "{text}");
        }
        // Without the outer bars, a short row, and a bar inside a cell.
        let Part::Table(table) = &parts("a | b\n--- | ---\n1 |\nx \\| y | z\nnot a row any more")[0] else { panic!("no table") };
        assert_eq!(table.header, ["a", "b"]);
        assert_eq!(table.rows, [vec!["1".to_string(), String::new()], vec!["x | y".to_string(), "z".to_string()]]);
    }
}
