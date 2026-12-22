//! Reading Claude Code's input box ("composer") from its styled screen.
//!
//! The guarded wake only types into an input box it can read as empty. The
//! box is between the last two horizontal rules; its first line starts with
//! `❯`, later lines are indented two spaces, and the footer shows
//! `-- INSERT --` in Vim insert mode. Some footer shortcuts are visible
//! only while the box is empty. A grey `❯` means a turn is running.
//! Reading uses a styled capture (`tmux capture-pane -e`) to preserve that
//! distinction. Anything outside this layout reads as `Unknown`.
//!
//! Recalled history, pasted-image tags, suggestions and multiline boxes read
//! as drafts, even if visible lines are blank (the rest may be scrolled out
//! of view). A pane too short to show the layout reads as `Unknown`.
//! Known dim empty-box hints read as empty only with the cursor at the start
//! of a single-line box; their text stays available for submission checks.

/// The fewest rows a pane needs for its input box to be read.
pub const MIN_ROWS: usize = 20;
/// The most lines an input box is searched for.
const MAX_BOX_LINES: usize = 60;

/// A cell's foreground colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fg {
    #[default]
    Default,
    /// SGR 30–37 / 90–97, as 0–15.
    Basic(u8),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub fg: Fg,
    pub dim: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub style: Style,
}

/// One screen line as styled cells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line(pub Vec<Cell>);

impl Line {
    pub fn text(&self) -> String {
        self.0.iter().map(|c| c.ch).collect()
    }
    fn is_blank(&self) -> bool {
        self.0.iter().all(|c| c.ch.is_whitespace())
    }
    fn cells_from(&self, n: usize) -> &[Cell] {
        &self.0[n.min(self.0.len())..]
    }
}

fn apply_sgr(style: &mut Style, params: &str) {
    let nums: Vec<u16> = if params.is_empty() {
        vec![0]
    } else {
        params
            .split([';', ':'])
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let mut i = 0;
    while i < nums.len() {
        match nums[i] {
            0 => *style = Style::default(),
            2 => style.dim = true,
            22 => style.dim = false,
            n @ 30..=37 => style.fg = Fg::Basic((n - 30) as u8),
            n @ 90..=97 => style.fg = Fg::Basic((n - 90 + 8) as u8),
            39 => style.fg = Fg::Default,
            38 | 48 => {
                let fg = nums[i] == 38;
                match nums.get(i + 1) {
                    Some(5) => {
                        if fg && let Some(&n) = nums.get(i + 2) {
                            style.fg = Fg::Indexed(n as u8);
                        }
                        i += 2;
                    }
                    Some(2) => {
                        if fg && i + 4 < nums.len() {
                            style.fg =
                                Fg::Rgb(nums[i + 2] as u8, nums[i + 3] as u8, nums[i + 4] as u8);
                        }
                        i += 4;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// Split a `capture-pane -e` capture into styled lines. Style carries across
/// lines, as tmux writes it. Escape sequences other than SGR are dropped.
pub fn parse(capture: &str) -> Vec<Line> {
    let mut lines = vec![Line::default()];
    let mut style = Style::default();
    let mut chars = capture.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    let mut params = String::new();
                    let mut fin = None;
                    for p in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&p) {
                            fin = Some(p);
                            break;
                        }
                        params.push(p);
                    }
                    if fin == Some('m') {
                        apply_sgr(&mut style, &params);
                    }
                }
                Some(']') => {
                    // OSC: up to BEL or ST.
                    while let Some(p) = chars.next() {
                        if p == '\x07' {
                            break;
                        }
                        if p == '\x1b' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' => lines.push(Line::default()),
            '\r' => {}
            c if c.is_control() => {}
            c => lines.last_mut().unwrap().0.push(Cell { ch: c, style }),
        }
    }
    if capture.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// The plain text of a styled capture, for the state rules.
pub fn plain(lines: &[Line]) -> String {
    let mut out = String::new();
    for l in lines {
        out.push_str(l.text().trim_end());
        out.push('\n');
    }
    out
}

/// The pane's width and cursor, read with the capture. Without them the
/// readings that depend on them fail closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub width: usize,
    pub cursor_x: usize,
    pub cursor_y: usize,
}

/// What the input box shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// A known empty-box hint whose text cells are all dim.
    pub dim_placeholder: bool,
    /// The box's lines, without the prompt marker or continuation indent.
    /// Leading spaces are kept; trailing spaces can't be seen in a capture
    /// (the cursor stands in for them).
    pub lines: Vec<String>,
    /// The vendor marks a running turn on the box itself.
    pub busy: bool,
    /// The footer explicitly shows Vim insert mode.
    pub vim_insert: bool,
    /// The mode footer shows a shortcut reserved for empty input.
    empty_shortcut: bool,
    /// The cursor as (box line, column after the indent), if it is in the box.
    pub cursor: Option<(usize, usize)>,
    /// Columns available to text on each box line.
    pub text_width: Option<usize>,
}

/// The reading the wake decides on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    Empty,
    Draft,
    Busy,
    Unknown(String),
}

impl View {
    pub fn shows_queued_placeholder(&self) -> bool {
        self.lines == ["Press up to edit queued messages"]
    }

    pub fn reading(&self) -> Reading {
        if self.busy {
            return Reading::Busy;
        }
        if self.dim_placeholder && self.lines.len() == 1 && self.cursor == Some((0, 0)) {
            return Reading::Empty;
        }
        if self.lines.len() != 1 || !self.lines[0].trim().is_empty() {
            return Reading::Draft;
        }
        // A space can look like an empty box when the cursor is back at the start.
        match self.cursor {
            Some((0, x)) if x > 0 => Reading::Draft,
            Some((0, 0)) if self.vim_insert || self.empty_shortcut => Reading::Empty,
            Some((0, 0)) => Reading::Unknown("the blank input box could hold a space".into()),
            _ => Reading::Unknown("the cursor isn't where an empty input box puts it".into()),
        }
    }

    /// Verify a submitted message, including hard newlines and soft wrapping.
    /// Pasting can hide the empty-box shortcut without showing a mode marker.
    /// The caller separately checks pane identity, dialogs and turn state.
    pub fn holds_submission(&self, text: &str) -> bool {
        if self.lines.is_empty() {
            return false;
        }
        let (Some(width), Some(cursor)) = (self.text_width, self.cursor) else {
            return false;
        };
        let last = self.lines.len() - 1;
        if cursor != (last, self.lines[last].chars().count()) {
            return false;
        }
        let mut rest = text;
        for (i, line) in self.lines.iter().enumerate() {
            let Some(tail) = rest.strip_prefix(line) else {
                return false;
            };
            rest = tail;
            if i == last {
                return rest.is_empty();
            }
            if let Some(tail) = rest.strip_prefix('\n') {
                rest = tail;
                continue;
            }
            let next = &self.lines[i + 1];
            let word = next.split(' ').next().unwrap_or("");
            if !line.ends_with(' ')
                && !next.starts_with(' ')
                && !word.is_empty()
                && line.chars().count() + 1 + word.chars().count() > width
                && let Some(tail) = rest.strip_prefix(' ')
            {
                rest = tail;
                continue;
            }
            // A word longer than the pane wraps without an inserted space.
            if line.chars().count() != width {
                return false;
            }
        }
        false
    }

    /// Conservative ASCII-width estimate within Claude's paste limits.
    /// Wide/combining characters can fail the exact post-paste check.
    pub fn can_verify_submission(&self, text: &str, rows: usize) -> bool {
        // Claude Code 2.1.326 folds a paste of more than 3 lines or more than
        // 800 characters into `[Pasted text #N +K lines]`. Bytes are conservative.
        const MAX_PASTE_LINES: usize = 3;
        const MAX_PASTE_BYTES: usize = 800;
        let Some(width) = self.text_width.filter(|width| *width > 0) else {
            return false;
        };
        text.len() <= MAX_PASTE_BYTES
            && text.split('\n').count() <= MAX_PASTE_LINES
            && text
                .split('\n')
                .map(|line| line.chars().count().max(1).div_ceil(width))
                .sum::<usize>()
                <= (rows / 2).min(10)
    }

    /// The box holds exactly `text`. A line break is accepted only where the
    /// vendor must have wrapped (the next word could not have fitted), and
    /// the cursor must sit right after the text, so trailing spaces show.
    pub fn holds(&self, text: &str) -> bool {
        if self.busy {
            return false;
        }
        let (Some(width), Some(cursor)) = (self.text_width, self.cursor) else {
            return false;
        };
        let last = self.lines.len() - 1;
        if cursor != (last, self.lines[last].chars().count()) {
            return false;
        }
        let mut joined = self.lines[0].clone();
        for pair in self.lines.windows(2) {
            let (line, next) = (&pair[0], &pair[1]);
            let word = next.split(' ').next().unwrap_or("");
            let soft = !line.is_empty()
                && !line.ends_with(' ')
                && !next.starts_with(' ')
                && !word.is_empty()
                && line.chars().count() + 1 + word.chars().count() > width;
            if !soft {
                return false;
            }
            joined.push(' ');
            joined.push_str(next);
        }
        joined == text
    }
}

/// Read the input box from a styled capture.
pub fn view(capture: &str, geometry: Option<Geometry>) -> Result<View, String> {
    let mut lines = parse(capture);
    if lines.len() < MIN_ROWS {
        return Err(format!(
            "the pane has {} rows; at least {MIN_ROWS} are needed to read its input box",
            lines.len()
        ));
    }
    while lines.last().is_some_and(Line::is_blank) {
        lines.pop();
    }
    let (first, mut view) = claude_view(&lines)?;
    if let Some(g) = geometry {
        view.text_width = Some(g.width.saturating_sub(4));
        let row = g.cursor_y.checked_sub(first);
        view.cursor = row
            .filter(|&r| r < view.lines.len() && g.cursor_x >= 2)
            .map(|r| (r, g.cursor_x - 2));
    }
    Ok(view)
}

/// Read the input box straight to a decision.
pub fn read(capture: &str, geometry: Option<Geometry>) -> Reading {
    match view(capture, geometry) {
        Ok(v) => v.reading(),
        Err(why) => Reading::Unknown(why),
    }
}

fn is_rule(line: &Line) -> bool {
    let t = line.text();
    let t = t.trim();
    t.chars().count() >= 10 && t.starts_with("──") && t.ends_with("──")
}

/// Text after the first `n` cells, without the padding at the end.
fn text_after(line: &Line, n: usize) -> String {
    line.cells_from(n)
        .iter()
        .map(|c| c.ch)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Continuation lines are indented two spaces (or blank).
fn continuation(line: &Line) -> Option<String> {
    if line.is_blank() {
        return Some(String::new());
    }
    line.text().starts_with("  ").then(|| text_after(line, 2))
}

/// A Vim mode marker starts an indented footer item.
fn shows_vim_insert(line: &Line) -> bool {
    line.text()
        .trim_end()
        .strip_prefix("  ")
        .is_some_and(|item| item == "-- INSERT --" || item.starts_with("-- INSERT -- "))
}

/// Recognize an empty-only item in a known mode line.
fn shows_empty_shortcut(line: &Line) -> bool {
    const MANUAL: &str = "⏸ manual mode on";
    const AUTO: &str = "⏵⏵ auto mode on (shift+tab to cycle)";
    let text = line.text();
    let Some((mode, items)) = text
        .trim_end()
        .strip_prefix("  ")
        .and_then(|footer| footer.split_once(" · "))
    else {
        return false;
    };
    let (preceding_item, shortcut) = match items.rsplit_once(" · ") {
        Some((item, shortcut)) => (Some(item), shortcut),
        None => (None, items),
    };
    let styled_cells = match (mode, shortcut, preceding_item) {
        (AUTO | MANUAL, "← 1 agent", None)
        | (MANUAL, "? for shortcuts", None)
        | (MANUAL, "← 1 agent", Some("? for shortcuts")) => shortcut.chars().count(),
        (MANUAL, "← 1 agent", Some(item)) if is_pr_badge(item) => shortcut.chars().count(),
        (MANUAL, "← for agents", Some("? for shortcuts")) => text.trim().chars().count(),
        _ => return false,
    };
    // A plain-text quote of the footer has no vendor shortcut styling.
    line.0
        .iter()
        .rev()
        .skip_while(|cell| cell.ch.is_whitespace())
        .take(styled_cells)
        .filter(|cell| !cell.ch.is_whitespace())
        .all(|cell| cell.style.fg != Fg::Default)
}

fn is_pr_badge(item: &str) -> bool {
    item.strip_prefix("PR #").is_some_and(|number| {
        matches!(number.as_bytes().first(), Some(b'1'..=b'9'))
            && number.bytes().all(|digit| digit.is_ascii_digit())
    })
}

/// Only the observed transcript write warning can precede the mode line.
fn shows_transcript_write_warning(line: &Line) -> bool {
    const WARNING: &str = concat!(
        "  ⚠ Transcript writes are failing (read-only filesystem — EROFS)",
        " · recent messages may not be saved for resume",
    );
    line.text().trim_end() == WARNING
        && line
            .0
            .get(2)
            .is_some_and(|cell| cell.style.fg != Fg::Default)
}

/// The box's first screen row and its view (geometry not yet applied).
fn claude_view(lines: &[Line]) -> Result<(usize, View), String> {
    let n = lines.len();
    let bottom = (n.saturating_sub(4)..n)
        .rev()
        .find(|&i| is_rule(&lines[i]))
        .ok_or("no input box (no rule above the footer)")?;
    let top = (bottom.saturating_sub(MAX_BOX_LINES + 1)..bottom)
        .rev()
        .find(|&i| is_rule(&lines[i]))
        .ok_or("no input box (no top rule)")?;
    let rows = &lines[top + 1..bottom];
    let first = rows.first().ok_or("the input box has no lines")?;
    let marker = first.0.first().ok_or("the input box has no prompt")?;
    if marker.ch != '❯' {
        return Err(format!(
            "the input box starts with `{}`, not `❯`",
            marker.ch
        ));
    }
    if !matches!(first.0.get(1).map(|c| c.ch), Some(' ' | '\u{a0}') | None) {
        return Err("no space after the prompt".into());
    }
    let busy = marker.style.fg != Fg::Default || marker.style.dim;
    let mut text = vec![text_after(first, 2)];
    // Do not hide arbitrary dim suggestions or any non-dim typed text.
    let dim_placeholder = (text[0] == "Once fixed, resend your message"
        || (text[0].starts_with("Try \"") && text[0].ends_with('"')))
        && first.cells_from(2).iter().all(|c| c.style.dim);
    for row in &rows[1..] {
        text.push(continuation(row).ok_or("an input box line isn't indented")?);
    }
    let footer = &lines[bottom + 1..];
    let mode_line = match footer {
        [warning, mode, ..] if shows_transcript_write_warning(warning) => Some(mode),
        _ => footer.first(),
    };
    Ok((
        top + 1,
        View {
            dim_placeholder,
            lines: text,
            busy,
            vim_insert: footer.iter().any(shows_vim_insert),
            empty_shortcut: !busy && mode_line.is_some_and(shows_empty_shortcut),
            cursor: None,
            text_width: None,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgr_state_carries_across_lines() {
        let lines = parse("\x1b[38;5;244m──\n\x1b[39m❯ a \x1b[2mdim\x1b[0m\n");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].0[0].style.fg, Fg::Indexed(244));
        assert_eq!(lines[1].0[0].style.fg, Fg::Default);
        assert!(lines[1].0[4].style.dim);
        assert_eq!(plain(&lines), "──\n❯ a dim\n");
    }

    #[test]
    fn other_escapes_are_dropped() {
        let lines = parse("a\x1b]8;;http://x\x1b\\b\x1b[2Kc\x07\n");
        assert_eq!(lines[0].text(), "abc");
    }

    fn screen(rows: &[&str]) -> String {
        let mut s = "\n".repeat(30);
        for r in rows {
            s.push_str(r);
            s.push('\n');
        }
        s
    }

    #[test]
    fn claude_rule_labels_and_markers() {
        let rule = "─".repeat(40);
        let labelled = format!("─── History 1/1 {}", "─".repeat(30));
        let s = screen(&[&labelled, "❯\u{a0}recalled text", &rule, "  -- INSERT --"]);
        assert_eq!(read(&s, None), Reading::Draft);
        let s = screen(&[&rule, "! ls", &rule, "  footer"]);
        assert!(matches!(read(&s, None), Reading::Unknown(_)));
        let s = screen(&[&rule, "\x1b[31m❯\x1b[39m ", &rule, "  footer"]);
        assert_eq!(read(&s, None), Reading::Busy);
    }

    #[test]
    fn short_panes_are_unknown() {
        let rule = "─".repeat(40);
        let s = format!("{rule}\n❯ \n{rule}\n  -- INSERT --\n");
        assert!(matches!(read(&s, None), Reading::Unknown(_)));
    }

    fn view_of(lines: &[&str], width: usize) -> View {
        let last = lines.len() - 1;
        View {
            dim_placeholder: false,
            lines: lines.iter().map(|l| l.to_string()).collect(),
            busy: false,
            vim_insert: true,
            empty_shortcut: false,
            cursor: Some((last, lines[last].chars().count())),
            text_width: Some(width),
        }
    }

    #[test]
    fn typing_budget_matches_claude_paste_folding() {
        let v = view_of(&[""], 200);
        assert!(v.can_verify_submission("one\ntwo\nthree", 40));
        assert!(!v.can_verify_submission("one\ntwo\nthree\nfour", 40));
        assert!(v.can_verify_submission(&"x".repeat(800), 40));
        assert!(!v.can_verify_submission(&"x".repeat(801), 40));
        assert!(!v.can_verify_submission(&"é".repeat(401), 40));
        assert!(!view_of(&[""], 20).can_verify_submission(&"x".repeat(201), 40));
    }

    #[test]
    fn wide_character_cursor_is_not_mistaken_for_exact_ascii_width() {
        let mut v = view_of(&["界"], 40);
        v.cursor = Some((0, 2));
        assert!(v.can_verify_submission("界", 40));
        assert!(!v.holds_submission("界"));
    }

    #[test]
    fn holding_text_is_exact_but_for_soft_wraps() {
        let text = "brg: one two three";
        assert!(view_of(&[text], 40).holds(text));
        // Wrapped where "three" could not have fitted on the first line.
        assert!(view_of(&["brg: one two", "three"], 14).holds(text));
        // A break where "three" would have fitted is a typed newline.
        assert!(!view_of(&["brg: one two", "three"], 40).holds(text));
        // Changed spacing, extra text, leading text.
        assert!(!view_of(&["brg: one  two three"], 40).holds(text));
        assert!(!view_of(&["brg: onetwo three"], 40).holds(text));
        assert!(!view_of(&["brg: one two three four"], 40).holds(text));
        assert!(!view_of(&[" brg: one two three"], 40).holds(text));
        assert!(!view_of(&["brg: one two", " three"], 14).holds(text));
        // Trailing spaces show only through the cursor.
        let mut v = view_of(&[text], 40);
        v.cursor = Some((0, text.len() + 1));
        assert!(!v.holds(text));
        v.cursor = None;
        assert!(!v.holds(text));
        v.cursor = Some((0, text.len()));
        v.text_width = None;
        assert!(!v.holds(text));
    }

    #[test]
    fn claude_blank_box_needs_the_cursor() {
        let mut v = view_of(&[""], 40);
        v.cursor = Some((0, 0));
        assert_eq!(v.reading(), Reading::Empty);
        // Typed spaces moved the cursor.
        v.cursor = Some((0, 3));
        assert_eq!(v.reading(), Reading::Draft);
        // A space at the start of the box needs independent evidence.
        v.cursor = Some((0, 0));
        v.vim_insert = false;
        assert!(matches!(v.reading(), Reading::Unknown(_)));
        v.vim_insert = true;
        v.cursor = None;
        assert!(matches!(v.reading(), Reading::Unknown(_)));
    }
}
