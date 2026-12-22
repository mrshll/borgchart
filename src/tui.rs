//! `brg status -w` (a refreshing table) and `brg status -i` (an interactive
//! screen), for one team or, with none named, every team.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table, TableState};

use crate::address::{self, Instance};
use crate::bus::time::parse_utc;
use crate::runtime::{self, StatusRow};
use crate::tree;

mod activity;
mod colours;
mod console;
mod refresh_progress;

use colours::{BLOCKED_ACCENT, QUIET, RootColours, root_of};

const REFRESH: Duration = Duration::from_secs(2);
const SELECTION: &str = "> ";
const FOLD_INSTANCE: &str = "~";

fn relative_age(since: Option<SystemTime>, now: SystemTime) -> String {
    let Some(age) = since.and_then(|at| now.duration_since(at).ok()) else {
        return "?".into();
    };
    let secs = age.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ if secs / 86400 <= 999 => format!("{}d", secs / 86400),
        _ => "999+".into(),
    }
}

fn safe_chars(text: &str) -> impl Iterator<Item = char> {
    text.chars().filter_map(|c| match c {
        '\n' => Some(c),
        '\t' => Some(' '),
        '\u{061c}'
        | '\u{200e}'
        | '\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' => None,
        c if c.is_control() => None,
        _ => Some(c),
    })
}

/// Spinner cadence; data is still read only at the chosen refresh interval.
pub const SPIN_INTERVAL: Duration = Duration::from_millis(500);

/// Painted watch uses the same tree renderer as interactive status.
#[allow(clippy::too_many_arguments)]
fn watch_draw(
    frame: &mut ratatui::Frame,
    sections: &[Section],
    headers: bool,
    messages: bool,
    selected: Option<&str>,
    feed: Option<&crate::graph::feed::Feed>,
    motion: &mut crate::graph::layout::Motion,
    now: Duration,
    errors: [&str; 2],
    refreshed: SystemTime,
    all: bool,
) {
    let Rect { width, height, .. } = frame.area();
    let title = sections.first().map_or("", |s| s.header.as_str());
    let title = if headers { "teams" } else { title };
    if messages {
        let section = selected_source(sections, selected);
        if let Some(section) = section {
            let header = if headers && sections.len() > 1 {
                let i = sections
                    .iter()
                    .position(|s| s.inst.id == section.inst.id)
                    .unwrap();
                format!("tree {}/{} · {}", i + 1, sections.len(), section.header)
            } else {
                section.header.clone()
            };
            frame.render_widget(Paragraph::new(header), Rect::new(0, 1, width, 1));
        }
        let area = Rect::new(0, 2, width, height.saturating_sub(3));
        if let (Some(section), Some(feed)) = (section, feed) {
            let nodes = crate::graph::layout::nodes(
                &section.rows,
                &section.inst.id,
                section.inst.record.parent.as_deref(),
                feed,
            );
            crate::graph::draw::draw(
                frame,
                area,
                &nodes,
                &section.inst.id,
                feed,
                motion,
                now,
                std::time::SystemTime::now(),
            );
        } else {
            let prompt = if section.is_some() && !errors[1].is_empty() {
                errors[1]
            } else {
                "there are no teams to show"
            };
            frame.render_widget(Paragraph::new(prompt), area);
        }
    } else {
        draw(
            frame,
            title,
            sections,
            headers,
            &mut TableState::default(),
            "",
            None,
            true,
            working(sections).then(|| (now.as_millis() / SPIN_INTERVAL.as_millis()) as usize),
            None,
            refreshed,
        );
    }
    let rows: Vec<_> = sections.iter().flat_map(|s| s.rows.clone()).collect();
    frame.render_widget(
        Paragraph::new(summary_line(&rows, true)),
        Rect::new(0, 0, width, 1),
    );
    let tabs = if messages {
        "tree │ ▸messages"
    } else {
        "▸tree │ messages"
    };
    let x = width.saturating_sub(18);
    frame.render_widget(Paragraph::new(tabs), Rect::new(x, 0, width - x, 1));
    let footer = Rect::new(0, height.saturating_sub(1), width, 1);
    frame.render_widget(Clear, footer);
    let error = errors.into_iter().find(|e| !e.is_empty()).unwrap_or("");
    frame.render_widget(
        Paragraph::new(if error.is_empty() {
            format!(
                "{}Tab {} · {}q quit · refreshed {} UTC",
                if messages && headers && sections.len() > 1 {
                    "j/k tree · "
                } else {
                    ""
                },
                if messages { "tree" } else { "messages" },
                if messages {
                    String::new()
                } else {
                    format!("{} · ", all_hint(all))
                },
                clock(epoch(refreshed))
            )
        } else {
            error.into()
        }),
        footer,
    );
}
fn watch_key(
    messages: &mut bool,
    selected: &mut Option<String>,
    sections: &[Section],
    code: KeyCode,
    modifiers: KeyModifiers,
    all: &mut bool,
) -> bool {
    match code {
        KeyCode::Char('j' | 'k') | KeyCode::Down | KeyCode::Up
            if *messages && sections.len() > 1 =>
        {
            let i = sections
                .iter()
                .position(|s| Some(&s.inst.id) == selected.as_ref())
                .unwrap_or(0);
            let step = if matches!(code, KeyCode::Char('j') | KeyCode::Down) {
                1
            } else {
                sections.len() - 1
            };
            *selected = Some(sections[(i + step) % sections.len()].inst.id.clone());
            true
        }
        KeyCode::Tab => {
            *messages = !*messages;
            true
        }
        KeyCode::Char('a') if !*messages => {
            *all = !*all;
            true
        }
        KeyCode::Char('q') | KeyCode::Esc => false,
        KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => false,
        _ => true,
    }
}

fn selected_source<'a>(sections: &'a [Section], selected: Option<&str>) -> Option<&'a Section> {
    sections
        .iter()
        .find(|s| Some(s.inst.id.as_str()) == selected)
        .or_else(|| sections.first())
}

/// `brg status -w`: tabs on painted terminals, the plain stream otherwise.
pub fn watch(one: Option<&Instance>, interval: Duration) -> Result<(), String> {
    use crate::{
        bus::{layout::StorePaths, store},
        graph::{feed::Feed, layout::Motion},
    };
    use std::io::IsTerminal;
    if !tree::colour_wanted(std::io::stdout().is_terminal()) {
        return watch_plain(one, interval);
    }
    let mut all = false;
    let mut error = String::new();
    let mut sections = load(one, all, &mut error)?;
    let mut source = None;
    let mut selected = None;
    let mut feed = None;
    let mut motion = Motion::default();
    let mut messages = false;
    let mut follower_error = String::new();
    let mut refresh_time = SystemTime::now();
    let mut terminal = ratatui::try_init().map_err(|e| format!("cannot start the screen: {e}"))?;
    // Alternate-screen entry may leave old terminal contents visible.
    if let Err(e) = terminal.clear() {
        ratatui::restore();
        return Err(format!("cannot clear the screen: {e}"));
    }
    let start = Instant::now();
    let mut refreshed = Instant::now();
    let mut refresh_now = false;
    let mut polled = Instant::now() - store::POLL;
    let result = (|| {
        loop {
            let refresh = std::mem::take(&mut refresh_now) || refreshed.elapsed() >= interval;
            if refresh {
                match load(one, all, &mut error) {
                    Ok(new) => {
                        sections = new;
                        refresh_time = SystemTime::now();
                    }
                    Err(e) => error = e,
                }
                refreshed = Instant::now();
            }
            let section = selected_source(&sections, selected.as_deref());
            selected = section.map(|s| s.inst.id.clone());
            if selected != source || (refresh && feed.is_none()) {
                if selected != source {
                    follower_error.clear();
                }
                source = selected.clone();
                motion = Motion::default();
                feed = section
                    .map(|s| Feed::open(StorePaths::new(&s.inst.state)))
                    .transpose()
                    .unwrap_or_else(|e| {
                        follower_error = e;
                        None
                    });
            }
            if polled.elapsed() >= store::POLL {
                if let Some(feed) = &mut feed {
                    follower_error = feed.poll(start.elapsed()).err().unwrap_or_default();
                }
                polled = Instant::now();
            }
            terminal
                .draw(|f| {
                    watch_draw(
                        f,
                        &sections,
                        one.is_none(),
                        messages,
                        selected.as_deref(),
                        feed.as_ref(),
                        &mut motion,
                        start.elapsed(),
                        [&error, &follower_error],
                        refresh_time,
                        all,
                    )
                })
                .map_err(|e| e.to_string())?;
            let moving = messages
                && (feed.as_ref().is_some_and(|f| f.moving(start.elapsed()))
                    || motion.moving(start.elapsed()));
            let mut timeout = interval
                .saturating_sub(refreshed.elapsed())
                .min(store::POLL.saturating_sub(polled.elapsed()));
            if moving {
                timeout = timeout.min(Duration::from_millis(80));
            }
            if !messages && working(&sections) {
                let step = SPIN_INTERVAL.as_millis() as u64;
                let remaining = step - start.elapsed().as_millis() as u64 % step;
                timeout = timeout.min(Duration::from_millis(remaining));
            }
            if event::poll(timeout).map_err(|e| e.to_string())?
                && let Event::Key(key) = event::read().map_err(|e| e.to_string())?
                && key.kind == KeyEventKind::Press
            {
                let was_all = all;
                if !watch_key(
                    &mut messages,
                    &mut selected,
                    &sections,
                    key.code,
                    key.modifiers,
                    &mut all,
                ) {
                    return Ok(());
                }
                refresh_now = all != was_all;
            }
        }
    })();
    ratatui::restore();
    result
}

fn epoch(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Keep the pre-existing watch stream byte-for-byte without terminal painting.
fn watch_plain(one: Option<&Instance>, interval: Duration) -> Result<(), String> {
    loop {
        let (text, rows) = match one {
            Some(inst) => {
                let rows = runtime::status(inst)?;
                (runtime::render_status(&runtime::header(inst), &rows), rows)
            }
            None => every_text()?,
        };
        let footer = format!(
            "refreshed {} UTC · Ctrl-C to stop",
            clock(epoch(SystemTime::now()))
        );
        let mut out = std::io::stdout();
        if std::io::IsTerminal::is_terminal(&out) {
            let _ = write!(
                out,
                "\x1b[H\x1b[2J{}\n\n{text}\n{footer}\n",
                runtime::summary_band(&rows, false)
            );
        } else {
            let _ = write!(
                out,
                "\x1b[H\x1b[2J{text}\n{}\n{footer}\n",
                runtime::summary(&rows, false)
            );
        }
        let _ = out.flush();
        std::thread::sleep(interval);
    }
}

fn working(sections: &[Section]) -> bool {
    sections
        .iter()
        .flat_map(|s| &s.rows)
        .any(|r| runtime::status_look(r).tone == tree::Tone::Busy)
}

/// `HH:MM:SS` of a UTC epoch second.
fn clock(epoch: u64) -> String {
    let day = epoch % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3600, day % 3600 / 60, day % 60)
}

/// Every team's header and tree, read again now, and all their rows; a
/// team whose status fails shows its error in its place.
fn every_text() -> Result<(String, Vec<StatusRow>), String> {
    let (all, errors) = address::every()?;
    if all.is_empty() && errors.is_empty() {
        return Ok((format!("{}\n", address::known()), Vec::new()));
    }
    let mut text = String::new();
    let mut every = Vec::new();
    for error in errors {
        text.push_str(&format!("{error}\n"));
    }
    for inst in &all {
        match runtime::status(inst) {
            Ok(rows) => {
                text.push_str(&runtime::render_status(&runtime::header(inst), &rows));
                every.extend(rows);
            }
            Err(e) => text.push_str(&format!("{}: {e}\n", inst.id)),
        }
    }
    Ok((text, every))
}

/// One team on the screen, with the full rows and the tree drawn from them.
struct Section {
    inst: Instance,
    header: String,
    rows: Vec<StatusRow>,
    tree: Vec<StatusRow>,
}

impl Section {
    fn from_status(inst: Instance, rows: Result<Vec<StatusRow>, String>, all: bool) -> Self {
        let (header, rows) = match rows {
            Ok(rows) => (runtime::header_as(&inst, true), rows),
            Err(e) => (format!("{}: {e}", inst.id), Vec::new()),
        };
        Self::new(inst, header, rows, all)
    }

    fn new(inst: Instance, header: String, rows: Vec<StatusRow>, all: bool) -> Self {
        let mut section = Self {
            inst,
            header,
            rows,
            tree: Vec::new(),
        };
        section.refold(all);
        section
    }

    fn refold(&mut self, all: bool) {
        let tree_rows = runtime::display_rows(&self.rows);
        self.tree = if all {
            live_first(tree_rows)
        } else {
            fold(runtime::hide_empty_roles(tree_rows))
        };
    }
}

/// The named team, or every team read from the registry now. With
/// every team, one whose status fails shows its error as its header.
/// `all` shows every row, including roles that a terminal usually hides.
fn load(one: Option<&Instance>, all: bool, errors: &mut String) -> Result<Vec<Section>, String> {
    match one {
        Some(inst) => {
            let rows = runtime::status(inst)?;
            errors.clear();
            Ok(vec![Section::from_status(inst.clone(), Ok(rows), all)])
        }
        None => {
            let (instances, failed) = address::every()?;
            *errors = root_errors(&failed);
            Ok(instances
                .into_iter()
                .map(|inst| {
                    let rows = runtime::status(&inst);
                    Section::from_status(inst, rows, all)
                })
                .collect())
        }
    }
}

fn root_errors(errors: &[String]) -> String {
    safe_chars(&errors.join(" · ").replace('\n', " ")).collect()
}

/// Keep marked rows and their ancestors, then summarize each parent's hidden children.
fn fold(rows: Vec<StatusRow>) -> Vec<StatusRow> {
    let parents: BTreeMap<_, _> = runtime::status_nodes(&rows)
        .into_iter()
        .map(|node| (node.id, node.parent))
        .collect();
    let mut kept = BTreeSet::new();
    for row in rows.iter().filter(|r| {
        runtime::status_look(r).mark.is_some()
            || r.kind == "plugin"
            || r.plugins.iter().any(|(_, tone)| *tone == tree::Tone::Alert)
    }) {
        let mut key = runtime::status_key(row);
        while kept.insert(key.clone()) {
            let Some(Some(parent)) = parents.get(&key) else {
                break;
            };
            key = parent.clone();
        }
    }
    let mut visible = Vec::new();
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for row in rows {
        let key = runtime::status_key(&row);
        if kept.contains(&key) {
            visible.push(row);
        } else {
            let parent = parents
                .get(&key)
                .and_then(Option::as_deref)
                .filter(|parent| parents.contains_key(*parent));
            if parent.is_none_or(|parent| kept.contains(parent)) {
                groups.entry(parent).or_default().push(row);
            }
        }
    }
    visible.extend(groups.into_iter().map(|(parent, rows)| StatusRow {
        kind: "fold",
        // The reserved instance keeps each group's key stable and sorts it last.
        instance: FOLD_INSTANCE.into(),
        name: parent.unwrap_or_default().into(),
        parent: parent.map(str::to_owned),
        state: String::new(),
        detail: Some(fold_label(&rows)),
        unacked: None,
        delivery: None,
        running: None,
        expected_running: false,
        input_unreadable: false,
        ..rows[0].clone()
    }));
    live_first(visible)
}

fn is_fold(row: &StatusRow) -> bool {
    row.instance == FOLD_INSTANCE
}

fn fold_label(rows: &[StatusRow]) -> String {
    let mut counts = BTreeMap::new();
    for row in rows {
        let (state, _) = row.state.split_once(" (").unwrap_or((&row.state, ""));
        let bucket = match (row.kind, state) {
            ("member", runtime::STOPPED) => (0, "stopped"),
            ("member", runtime::NOT_STARTED) => (1, "not started"),
            ("team", runtime::STOPPED) => (2, "stopped team"),
            ("role", "on demand") => (4, "on demand"),
            ("role", "not created") => (5, "not created"),
            _ => (6, state),
        };
        *counts.entry(bucket).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .map(|((order, label), count)| {
            let suffix = if count > 1 && order == 2 { "s" } else { "" };
            format!("{count} {label}{suffix}")
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The rows in the order the screen draws them: as `brg status` on a
/// terminal, siblings that are not running after the ones that are.
fn live_first(rows: Vec<StatusRow>) -> Vec<StatusRow> {
    let nodes = runtime::status_nodes(&rows);
    let mut rows: Vec<_> = rows.into_iter().map(Some).collect();
    tree::order_live_first(&nodes)
        .into_iter()
        .map(|(i, _)| rows[i].take().unwrap())
        .collect()
}

/// A screen line by what it shows: its team and, unless it is the
/// header line, its row's key.
fn line_key(sections: &[Section], (s, r): (usize, Option<usize>)) -> (String, Option<String>) {
    let section = &sections[s];
    (
        section.inst.id.clone(),
        r.map(|r| runtime::status_key(&section.tree[r])),
    )
}

/// Read the screen again, with the selection on the line it was on, if
/// that line is still drawn: `a` and a refresh add and remove lines above it.
fn reload(
    one: Option<&Instance>,
    all: bool,
    sections: &mut Vec<Section>,
    errors: &mut String,
    table_state: &mut TableState,
) {
    let Ok(new) = load(one, all, errors) else {
        return;
    };
    replace_sections(new, one.is_none(), sections, table_state);
}

fn replace_sections(
    new: Vec<Section>,
    headers: bool,
    sections: &mut Vec<Section>,
    table_state: &mut TableState,
) {
    let selected = selected_key(sections, headers, table_state);
    *sections = new;
    restore_selection(selected, sections, headers, table_state);
}

fn refold_sections(
    sections: &mut [Section],
    all: bool,
    headers: bool,
    table_state: &mut TableState,
) {
    let selected = selected_key(sections, headers, table_state);
    for section in sections.iter_mut() {
        section.refold(all);
    }
    restore_selection(selected, sections, headers, table_state);
}

fn selected_key(
    sections: &[Section],
    headers: bool,
    table_state: &TableState,
) -> Option<(String, Option<String>)> {
    table_state
        .selected()
        .and_then(|i| entries(sections, headers).get(i).copied())
        .map(|line| line_key(sections, line))
}

fn restore_selection(
    selected: Option<(String, Option<String>)>,
    sections: &[Section],
    headers: bool,
    table_state: &mut TableState,
) {
    if let Some(at) = selected.and_then(|key| {
        entries(sections, headers)
            .into_iter()
            .position(|line| line_key(sections, line) == key)
    }) {
        table_state.select(Some(at));
    }
}

/// The screen's lines: (section, row), where no row is the section's
/// header line. One team has no header lines: its header is the title.
fn entries(sections: &[Section], headers: bool) -> Vec<(usize, Option<usize>)> {
    let mut out = Vec::new();
    for (s, section) in sections.iter().enumerate() {
        if headers {
            out.push((s, None));
        }
        out.extend((0..section.tree.len()).map(|r| (s, Some(r))));
    }
    out
}

fn rgb((r, g, b): tree::Rgb) -> Color {
    Color::Rgb(r, g, b)
}

/// The same tones as `brg status` paints: the state cell in the row's tone,
/// and a row that is not running faded as a whole.
fn state_style(row: &StatusRow, colour: bool) -> Style {
    tone_style(runtime::status_look(row).tone, colour)
}

fn tone_style(tone: tree::Tone, colour: bool) -> Style {
    if !colour {
        return Style::default();
    }
    let bold = Style::default().add_modifier(Modifier::BOLD);
    match tone {
        tree::Tone::Plain => Style::default(),
        tree::Tone::Busy => bold.fg(rgb(tree::palette::BUSY)),
        tree::Tone::Team => bold.fg(rgb(tree::palette::TEAM)),
        tree::Tone::Alert => bold.fg(rgb(tree::palette::ALERT)),
        tree::Tone::Odd => Style::default().fg(rgb(tree::palette::ODD)),
        tree::Tone::Faded => Style::default().fg(rgb(tree::palette::FADED)),
    }
}

/// The same toned summary as the text status view.
fn summary_line(rows: &[StatusRow], colour: bool) -> Line<'static> {
    let title = if colour {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let mut spans = vec![Span::styled("borgchart", title), Span::raw("    ")];
    for (i, (text, tone)) in runtime::summary_band_parts(rows).into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        let (text, style) = if colour && tone == tree::Tone::Alert {
            (
                format!(" {text} "),
                tone_style(tone, colour).add_modifier(Modifier::REVERSED),
            )
        } else {
            (text, tone_style(tone, colour))
        };
        spans.push(Span::styled(text, style));
    }
    Line::from(spans)
}

fn all_hint(all: bool) -> &'static str {
    if all { "a fold" } else { "a show all" }
}

fn fold_action(all: bool) -> (&'static str, &'static str) {
    ("a", if all { "fold" } else { "all" })
}

enum TreeEnter {
    Expand,
    Attach,
}

impl TreeEnter {
    fn for_row(row: &StatusRow) -> Option<Self> {
        if is_fold(row) {
            Some(Self::Expand)
        } else if row.kind == "member"
            && row.state != runtime::STOPPED
            && row.state != runtime::NOT_STARTED
        {
            Some(Self::Attach)
        } else {
            None
        }
    }
}

fn tree_enter_hint(
    sections: &[Section],
    lines: &[(usize, Option<usize>)],
    selected: Option<usize>,
    height: usize,
) -> Option<(&'static str, &'static str)> {
    let &(section, row) = lines.get(selected.filter(|_| height > 0)?)?;
    let action = TreeEnter::for_row(&sections[section].tree[row?])?;
    Some((
        "enter",
        match action {
            TreeEnter::Expand => "expand",
            TreeEnter::Attach => "attach",
        },
    ))
}

fn draw_footer(
    frame: &mut ratatui::Frame,
    area: Rect,
    text: &str,
    hints: impl IntoIterator<Item = (&'static str, &'static str)>,
    colour: bool,
    team: Option<(&RootColours, &str)>,
) {
    let text: String = safe_chars(text.lines().next().unwrap_or_default()).collect();
    let mut line = Line::default();
    if let Some((colours, team)) = team {
        colours.push_root(&mut line, &text, team, colour);
    } else {
        line.push_span(Span::raw(text));
    }
    let width = usize::from(area.width);
    let key_style = Style::default().add_modifier(Modifier::BOLD);
    let action_style = tone_style(tree::Tone::Faded, colour);
    for (key, action) in hints {
        // Key names and actions are ASCII. Leave out a pair if it would clip.
        let used = line.width();
        let gap = if used == 0 { "" } else { "  " };
        if used + gap.len() + key.len() + 1 + action.len() <= width {
            line.push_span(Span::raw(gap));
            line.push_span(Span::styled(key, key_style));
            line.push_span(Span::raw(" "));
            line.push_span(Span::styled(action, action_style));
        }
    }
    frame.render_widget(Paragraph::new(line), area);
}

#[allow(clippy::too_many_arguments)]
fn draw(
    frame: &mut ratatui::Frame,
    title: &str,
    sections: &[Section],
    headers: bool,
    table_state: &mut TableState,
    message: &str,
    note: Option<&str>,
    colour: bool,
    spin: Option<usize>,
    interactive_all: Option<bool>,
    refreshed: SystemTime,
) -> usize {
    // Watch paints its own footer and keeps the two rows beneath the tree.
    let interactive = interactive_all.is_some();
    let [band, top, bottom] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(if interactive { 0 } else { 3 }),
        Constraint::Length(if interactive { 1 } else { 2 }),
    ])
    .areas(frame.area());
    let lines = entries(sections, headers);
    let (height, _) = draw_tree(
        frame,
        top,
        TreePane::Boxed(title),
        sections,
        &lines,
        table_state,
        note,
        colour,
        spin,
        refreshed,
    );
    let every: Vec<StatusRow> = sections.iter().flat_map(|s| s.rows.clone()).collect();
    let summary = summary_line(&every, colour);
    frame.render_widget(Paragraph::new(summary), band);
    if let Some(all) = interactive_all {
        let hints = tree_enter_hint(sections, &lines, table_state.selected(), height)
            .into_iter()
            .chain([fold_action(all), ("r", "refresh"), ("q", "quit")]);
        draw_footer(
            frame,
            bottom,
            message,
            hints.take_while(|_| message.is_empty()),
            colour,
            None,
        );
    }
    height
}

enum TreePane<'a> {
    Boxed(&'a str),
    Open {
        rule: Rect,
        title: &'a str,
        colours: &'a RootColours,
    },
}

fn owner_cells(
    name: String,
    state: String,
    vendor: String,
    row: &StatusRow,
    mark_at: usize,
    colours: &RootColours,
) -> [Cell<'static>; 3] {
    use tree::Tone;

    let look = runtime::status_look(row);
    let blocked = row.kind == "member" && row.state == "blocked";
    let neutral = if look.tone == Tone::Faded {
        Style::default().fg(QUIET)
    } else {
        Style::default()
    };
    let mark_style = match look.tone {
        Tone::Team => colours.style(&row.instance, true),
        Tone::Alert if blocked => Style::default().fg(BLOCKED_ACCENT),
        Tone::Alert => tone_style(Tone::Alert, true).remove_modifier(Modifier::BOLD),
        _ => neutral,
    };
    let mark_end = mark_at
        + name[mark_at..]
            .chars()
            .next()
            .expect("state mark cell")
            .len_utf8();
    let name_style = if look.italic {
        neutral.add_modifier(Modifier::ITALIC)
    } else if look.tone == Tone::Team {
        neutral.add_modifier(Modifier::BOLD)
    } else {
        neutral
    };
    let name = Cell::from(Line::from(vec![
        Span::styled(name[..mark_at].to_owned(), name_style),
        Span::styled(name[mark_at..mark_end].to_owned(), mark_style),
        Span::styled(name[mark_end..].to_owned(), name_style),
    ]));
    let state = if blocked {
        let (word, reason) = state[1..].split_at("blocked".len());
        Cell::from(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                word.to_owned(),
                Style::default()
                    .fg(BLOCKED_ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(reason.to_owned()),
        ]))
    } else {
        let style = match look.tone {
            Tone::Alert => neutral.add_modifier(Modifier::BOLD | Modifier::REVERSED),
            Tone::Busy => neutral.add_modifier(Modifier::BOLD),
            _ => neutral,
        };
        Cell::from(state).style(style)
    };
    [name, state, Cell::from(vendor).style(neutral)]
}

#[allow(clippy::too_many_arguments)]
fn draw_tree(
    frame: &mut ratatui::Frame,
    top: Rect,
    pane: TreePane<'_>,
    sections: &[Section],
    lines: &[(usize, Option<usize>)],
    table_state: &mut TableState,
    note: Option<&str>,
    colour: bool,
    spin: Option<usize>,
    refreshed: SystemTime,
) -> (usize, Vec<u16>) {
    let owner_colours = match pane {
        TreePane::Boxed(_) => None,
        TreePane::Open { colours, .. } => Some(colours),
    };
    let owner_mode = owner_colours.is_some();
    // The same tree and columns as `brg status`, each team's tree its own.
    let prefixes: Vec<BTreeMap<String, String>> = sections
        .iter()
        .map(|section| {
            let nodes = runtime::status_nodes(&section.tree);
            tree::order_live_first(&nodes)
                .into_iter()
                .map(|(i, p)| (nodes[i].id.clone(), p))
                .collect()
        })
        .collect();
    let prefix = |s: usize, row: &StatusRow| {
        prefixes[s]
            .get(&runtime::status_key(row))
            .map_or("", String::as_str)
    };
    // Reserve a separating space and four cells for the longest age, 999+.
    let state_with_age = |state: &str| Span::raw(state.trim_end()).width() as u16 + 1 + 4;
    let mut blocked_state_width = 0;
    let mut has_inline_detail = false;
    let cells: Vec<[String; 4]> = lines
        .iter()
        .map(|&(s, r)| {
            // A header line is drawn over its row below.
            let Some(r) = r else {
                return Default::default();
            };
            let r = &sections[s].tree[r];
            let prefix = prefix(s, r);
            if is_fold(r) {
                return [
                    format!("{prefix}▸"),
                    String::new(),
                    String::new(),
                    String::new(),
                ];
            }
            let name = format!(
                "{prefix}{} {}",
                tree::state_mark(runtime::status_look(r), spin).unwrap_or(' '),
                runtime::status_name(r)
            );
            let mut cols = runtime::status_cells(r, true);
            // An empty role without choices only has its creation state.
            if cols.len() == 1 {
                cols.insert(0, String::new());
                cols.push(String::new());
            }
            let [vendor, state, detail] = <[String; 3]>::try_from(cols).unwrap_or_default();
            let state = format!(" {state} ");
            let blocked = r.state == "blocked";
            if blocked {
                blocked_state_width = blocked_state_width.max(state_with_age(&state));
            }
            has_inline_detail |= !r.plugins.is_empty() || (!blocked && !detail.is_empty());
            [name, state, vendor, detail]
        })
        .collect();
    // Each column as wide as its widest cell, as `brg status` aligns them.
    let width = |i: usize| {
        cells
            .iter()
            .map(|c| c[i].chars().count())
            .max()
            .unwrap_or(0) as u16
    };
    let inner = if owner_mode {
        top
    } else {
        top.inner(Margin::new(1, 1))
    };
    let selecting = table_state.selected().is_some();
    let selection_width = if selecting { SELECTION.len() as u16 } else { 0 };
    // Keep room for names and inline details when the blocked state grows.
    let budget = inner.width.saturating_sub(selection_width + 3);
    let (name_text, vendor_text) = (width(0), width(2));
    let (mut name_width, mut state_width, mut vendor_width) =
        (name_text + 2, width(1) + 2, vendor_text + 2);
    if blocked_state_width > 0 {
        state_width = state_width.max(blocked_state_width + 3);
    }
    let mut detail_min = 10;
    if blocked_state_width > 0 && name_width + state_width + vendor_width + detail_min > budget {
        state_width = state_width.min(budget / 2);
        let fallback_space = budget - state_width;
        detail_min = if has_inline_detail {
            detail_min.min(fallback_space / 2)
        } else {
            0
        };
        let name_min = name_text.min(fallback_space - detail_min);
        if blocked_state_width <= budget - detail_min - name_min {
            state_width = state_width.max(blocked_state_width);
        }
        let remaining = budget - state_width - detail_min;
        // Use spare name padding for visible model text before clipping it.
        name_width = name_width
            .min(remaining)
            .min(remaining.saturating_sub(vendor_text).max(name_text));
        vendor_width = vendor_width.min(remaining - name_width);
    }
    let continuation_indent = |s, row| {
        let prefix_width = prefix(s, row).chars().count() as u16 + 2;
        (selection_width + prefix_width.min(name_width.saturating_sub(1))).min(inner.width)
    };
    let widths = [
        Constraint::Length(name_width),
        Constraint::Length(state_width),
        Constraint::Length(vendor_width),
        Constraint::Min(detail_min),
    ];
    let mut continuations = vec![Vec::new(); lines.len()];
    let mut heights = Vec::with_capacity(lines.len());
    let body: Vec<Row> = cells
        .into_iter()
        .zip(lines)
        .zip(&mut continuations)
        .map(
            |(([name, mut state, vendor, mut detail], &(s, r)), continuation)| {
                let r = r.map(|r| &sections[s].tree[r]);
                if let Some(r) = r.filter(|r| r.state == "blocked") {
                    if state_with_age(&state) <= state_width {
                        let age =
                            relative_age(r.blocked_since.as_deref().and_then(parse_utc), refreshed);
                        state.push_str(&age);
                        state.push(' ');
                    }
                    let (prompt, attach) = runtime::block_prompt(r);
                    let waiting = format!("waiting at {prompt}");
                    let hint = format!("{waiting}: `{attach}`");
                    let (before, waiting, after) = detail.split_once(&hint).map_or(
                        (detail.as_str(), "", ""),
                        |(before, after)| {
                            let waiting = match r.rule.as_deref() {
                                Some("trust-dialog" | "add-dir-dialog") => "",
                                _ => waiting.as_str(),
                            };
                            (
                                before.strip_suffix("; ").unwrap_or(before),
                                waiting,
                                after.strip_prefix("; ").unwrap_or(after),
                            )
                        },
                    );
                    let extra = [before, waiting, if selecting { "" } else { &attach }, after];
                    let indent = continuation_indent(s, r);
                    let continuation_width = usize::from(inner.width.saturating_sub(indent));
                    for line in extra.into_iter().flat_map(str::lines) {
                        let mut chunk = String::new();
                        let mut columns = 0;
                        for grapheme in Span::raw(line).styled_graphemes(Style::default()) {
                            let width = Span::raw(grapheme.symbol).width();
                            if columns + width > continuation_width && !chunk.is_empty() {
                                continuation.push(std::mem::take(&mut chunk));
                                columns = 0;
                            }
                            chunk.push_str(grapheme.symbol);
                            columns += width;
                        }
                        if !chunk.is_empty() {
                            continuation.push(chunk);
                        }
                    }
                    continuation.truncate(usize::from(inner.height.saturating_sub(1)));
                    detail.clear();
                }
                let height = 1 + continuation.len() as u16;
                heights.push(height);
                let style = r.map_or(Style::default(), |r| state_style(r, colour));
                let faded = tone_style(tree::Tone::Faded, colour);
                let [name, state, vendor] = if let Some((colours, r)) =
                    owner_colours.zip(r).filter(|(_, r)| colour && !is_fold(r))
                {
                    owner_cells(name, state, vendor, r, prefix(s, r).len(), colours)
                } else {
                    [
                        Cell::from(name).style({
                            let name = if r
                                .is_some_and(|r| runtime::status_look(r).tone == tree::Tone::Team)
                            {
                                style
                            } else {
                                style.remove_modifier(Modifier::BOLD)
                            };
                            if r.is_some_and(|r| runtime::status_look(r).italic) {
                                name.add_modifier(Modifier::ITALIC)
                            } else {
                                name
                            }
                        }),
                        Cell::from(Line::from(Span::styled(
                            state,
                            if colour
                                && r.is_some_and(|r| {
                                    runtime::status_look(r).tone == tree::Tone::Alert
                                })
                            {
                                style.add_modifier(Modifier::REVERSED)
                            } else if r
                                .is_some_and(|r| runtime::status_look(r).tone == tree::Tone::Team)
                            {
                                Style::default()
                            } else {
                                style
                            },
                        ))),
                        Cell::from(vendor).style(
                            if r.is_some_and(|r| runtime::status_look(r).tone == tree::Tone::Team) {
                                style.remove_modifier(Modifier::BOLD)
                            } else {
                                Style::default()
                            },
                        ),
                    ]
                };
                let row = Row::new(vec![
                    name,
                    state,
                    vendor,
                    // What a person must do next stays readable.
                    Cell::from(Line::from(r.map_or_else(Vec::new, |r| {
                        tree::detail_spans(&r.plugins, &detail, runtime::status_look(r).tone)
                            .into_iter()
                            .map(|(text, tone)| {
                                let style = if owner_mode && colour && tone == tree::Tone::Faded {
                                    Style::default().fg(QUIET)
                                } else {
                                    tone_style(tone, colour)
                                };
                                Span::styled(text.to_owned(), style)
                            })
                            .collect()
                    }))),
                ])
                .height(height);
                if !owner_mode
                    && r.is_some_and(|r| runtime::status_look(r).tone == tree::Tone::Faded)
                {
                    row.style(faded)
                } else {
                    row
                }
            },
        )
        .collect();
    let mut table = Table::new(body, widths)
        .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol(SELECTION);
    match pane {
        TreePane::Boxed(title) => {
            table = table.block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .border_style(tone_style(tree::Tone::Faded, colour))
                    .title(Span::styled(
                        format!(" {title} "),
                        Style::default().add_modifier(Modifier::BOLD),
                    )),
            );
        }
        TreePane::Open {
            rule,
            title,
            colours,
        } => {
            let overflow =
                heights.iter().map(|&h| usize::from(h)).sum::<usize>() > usize::from(inner.height);
            let position = table_state
                .selected()
                .filter(|_| overflow && !inner.is_empty())
                .and_then(|i| {
                    let &(s, r) = lines.get(i)?;
                    tree_position(
                        r.map(|r| &sections[s].tree[r]),
                        i + 1,
                        lines.len(),
                        rule,
                        title,
                        colours,
                        colour,
                    )
                });
            console::draw_rule(frame, rule, title, position, colour);
        }
    }
    frame.render_stateful_widget(table, top, table_state);
    // Headers and fold labels span the row without affecting the column widths.
    // Every team, and there are none: say so, as `brg status` does.
    if let Some(note) = note {
        frame.render_widget(Paragraph::new(format!("  {note}")), inner);
    }
    let offset = table_state.offset();
    let mut y = inner.y;
    for (i, &(s, r)) in lines.iter().enumerate().skip(offset) {
        if y >= inner.bottom() || inner.width == 0 {
            break;
        }
        let selected = table_state.selected() == Some(i);
        let row_y = y;
        y = y.saturating_add(heights[i]);
        if let Some(r) = r.filter(|_| !continuations[i].is_empty()) {
            let indent = continuation_indent(s, &sections[s].tree[r]);
            let text: Vec<_> = continuations[i]
                .iter()
                .map(|s| Line::raw(s.as_str()))
                .collect();
            // The table has already applied its cell styles across the full row height.
            let mut style = Style::reset();
            if selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            frame.render_widget(
                Paragraph::new(text).style(style),
                Rect::new(
                    inner.x + indent,
                    row_y + 1,
                    inner.width.saturating_sub(indent),
                    y.min(inner.bottom()) - row_y - 1,
                ),
            );
        }
        let (text, mut style, x) = match r.map(|r| &sections[s].tree[r]) {
            None => {
                let symbol = if selected { SELECTION } else { "  " };
                let section = &sections[s];
                let mut line = Line::raw(symbol);
                if let Some(colours) = owner_colours {
                    colours.push_root(&mut line, &section.header, &section.inst.id, colour);
                } else {
                    line.push_span(Span::raw(&section.header));
                }
                (line, Style::default().add_modifier(Modifier::BOLD), inner.x)
            }
            Some(row) if is_fold(row) => (
                Line::raw(row.detail.as_deref().unwrap_or_default()),
                tone_style(tree::Tone::Faded, colour),
                inner.x + selection_width + prefix(s, row).chars().count() as u16 + 2,
            ),
            Some(_) => continue,
        };
        if selected {
            style = style.add_modifier(Modifier::REVERSED);
        }
        frame.render_widget(
            Paragraph::new(text).style(style),
            Rect::new(x, row_y, inner.right().saturating_sub(x), 1),
        );
    }
    let height = if inner.is_empty() { 0 } else { inner.height };
    (usize::from(height), heights)
}

fn tree_position(
    row: Option<&StatusRow>,
    position: usize,
    total: usize,
    rule: Rect,
    title: &str,
    colours: &RootColours,
    colour: bool,
) -> Option<Line<'static>> {
    let count = format!("row {position}/{total}");
    if count.len() > console::rule_position_width(rule.width, "") {
        return None;
    }
    let address_width = console::rule_position_width(rule.width, title)
        .saturating_sub(count.len() + Span::raw(" · ").width());
    let Some(row) = row.filter(|row| row.kind == "member") else {
        return Some(Line::raw(count));
    };
    let suffix_width = row.name.len() + 1; // Include the slash.
    if address_width <= suffix_width {
        return Some(Line::raw(count));
    }
    let mut position = Line::default();
    let accent = (
        root_of(&row.instance).len(),
        colours.style(&row.instance, colour),
    );
    activity::push_clipped(
        &mut position,
        &runtime::status_key(row),
        address_width,
        suffix_width,
        Style::default(),
        Some(accent),
    );
    position.push_span(Span::raw(format!(" · {count}")));
    Some(position)
}

/// `brg status -i`. With no team, every team, each under its
/// header line; Enter attaches in the selected member's own team.
pub fn interactive(one: Option<&Instance>) -> Result<(), String> {
    let colour = tree::colour_wanted(true);
    let mut all = false;
    let mut owner = matches!(
        crate::bus::context::caller(None),
        Ok(crate::bus::context::Caller::External { name }) if name == crate::bus::context::OWNER
    )
    .then(console::Console::default);
    let owner_mode = owner.is_some();
    let mut errors = String::new();
    let (mut sections, mut terminal) = match &mut owner {
        Some(owner) => {
            let terminal = interactive_terminal(true)?;
            match owner.load(one) {
                Ok(sections) => (sections, terminal),
                Err(error) => {
                    restore_interactive(true);
                    return Err(error);
                }
            }
        }
        None => (load(one, all, &mut errors)?, interactive_terminal(false)?),
    };
    let headers = one.is_none();
    // One team: the same header line as `brg status` on a terminal (the
    // team and its working folder) as the title.
    let title = match one {
        Some(inst) => runtime::header_as(inst, true),
        None => "teams".to_string(),
    };
    let mut table_state = TableState::default().with_selected(Some(0));
    let mut message = String::new();
    let mut message_team = None;
    let mut last = Instant::now();
    let mut last_spin = Instant::now();
    let mut spin: usize = 0;
    let mut refresh = console::Refresh::new(
        owner
            .as_ref()
            .map_or_else(Default::default, |owner| owner.local_progress),
    );
    let mut redraw = true;
    let mut animate = false;
    let mut header_at = None;
    let mut lines = Vec::new();
    let (mut tree_height, mut tree_rows) = (0, Vec::new());
    let result = 'interactive: loop {
        if let Some(owner) = &mut owner {
            let ready = refresh.take_ready();
            redraw |= ready.is_some();
            if let Some(Ok(local)) = ready {
                let mut new = owner.apply(local);
                if all {
                    for section in &mut new {
                        section.refold(all);
                    }
                }
                replace_sections(new, headers, &mut sections, &mut table_state);
            }
            redraw |= refresh.start_due(one);
            owner.local_progress = refresh.progress;
        } else if last.elapsed() >= REFRESH {
            reload(one, all, &mut sections, &mut errors, &mut table_state);
            last = Instant::now();
        }

        let now = Instant::now();
        if redraw || !owner_mode {
            animate = colour && working(&sections);
        }
        if animate && now.duration_since(last_spin) >= SPIN_INTERVAL {
            spin = spin.wrapping_add(1);
            last_spin = now;
            redraw = true;
        }
        let header_changed = header_at.is_some_and(|at| now >= at);
        header_at = owner.as_ref().map(|owner| owner.next_header_change(now));
        if !owner_mode || redraw || header_changed {
            redraw = false;
            lines = entries(&sections, headers);
            // The list can shrink on a refresh.
            if owner_mode {
                table_state.select(
                    (!lines.is_empty())
                        .then(|| table_state.selected().unwrap_or(0).min(lines.len() - 1)),
                );
            } else if table_state.selected().is_some_and(|s| s >= lines.len()) {
                table_state.select(Some(lines.len().saturating_sub(1)));
            }
            let note = (!owner_mode && headers && sections.is_empty() && errors.is_empty())
                .then(address::known);
            (tree_height, tree_rows) = (0, Vec::new());
            if let Err(e) = terminal.draw(|f| {
                if let Some(owner) = &mut owner {
                    let rows: Vec<_> = sections.iter().flat_map(|s| s.rows.clone()).collect();
                    let empty_note = owner.empty_note.clone();
                    let refreshed = owner.refreshed;
                    owner.draw(
                        f,
                        &rows,
                        all,
                        (&message, message_team.as_deref()),
                        colour,
                        |f, mut area, pane| {
                            if let Some(inst) = one.filter(|_| area.height > 1) {
                                let header = sections.first().map_or(title.as_str(), |s| &s.header);
                                let header = activity::label(header, usize::from(area.width));
                                let mut line = Line::default();
                                owner
                                    .colours
                                    .push_root(&mut line, &header, &inst.id, colour);
                                f.render_widget(
                                    Paragraph::new(line)
                                        .style(Style::default().add_modifier(Modifier::BOLD)),
                                    Rect { height: 1, ..area },
                                );
                                area.y += 1;
                                area.height -= 1;
                            }
                            (tree_height, tree_rows) = draw_tree(
                                f,
                                area,
                                pane,
                                &sections,
                                &lines,
                                &mut table_state,
                                empty_note.as_deref(),
                                colour,
                                animate.then_some(spin),
                                refreshed,
                            );
                            tree_enter_hint(&sections, &lines, table_state.selected(), tree_height)
                        },
                    );
                } else {
                    tree_height = draw(
                        f,
                        &title,
                        &sections,
                        headers,
                        &mut table_state,
                        if message.is_empty() {
                            &errors
                        } else {
                            &message
                        },
                        note.as_deref(),
                        colour,
                        animate.then_some(spin),
                        Some(all),
                        SystemTime::now(),
                    );
                }
            }) {
                break Err(e.to_string());
            }
        }
        let mut timeout = if owner_mode {
            refresh.timeout()
        } else {
            REFRESH.saturating_sub(last.elapsed())
        };
        if animate {
            timeout = timeout.min(SPIN_INTERVAL.saturating_sub(last_spin.elapsed()));
        }
        if let Some(at) = header_at {
            timeout = timeout.min(at.saturating_duration_since(Instant::now()));
        }
        let polled = event::poll(timeout).map_err(|e| e.to_string());
        match polled {
            Err(e) => break Err(e),
            Ok(false) => continue,
            Ok(true) => {}
        }
        redraw = true;
        let key = match event::read() {
            Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => key,
            Err(error) if owner_mode => break Err(error.to_string()),
            _ => continue,
        };
        message.clear();
        message_team = None;
        let selected = table_state.selected().unwrap_or(0);
        if owner_mode {
            if let Some(movement) = console::Movement::from_key(key) {
                if let Some(selected) = table_state.selected() {
                    table_state.select(Some(movement.tree_target(
                        selected,
                        tree_height,
                        &tree_rows,
                    )));
                }
                continue;
            }
            if !key.modifiers.is_empty()
                && !(key.code == KeyCode::Char('c')
                    && key.modifiers.contains(KeyModifiers::CONTROL))
            {
                continue;
            }
        }
        let (inst, name) = 'target: {
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break 'interactive Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    break 'interactive Ok(());
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    if !lines.is_empty() {
                        table_state.select(Some((selected + 1).min(lines.len() - 1)));
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    table_state.select(Some(selected.saturating_sub(1)))
                }
                KeyCode::Char('a') => {
                    all = !all;
                    if owner_mode {
                        refold_sections(&mut sections, all, headers, &mut table_state);
                    } else {
                        reload(one, all, &mut sections, &mut errors, &mut table_state);
                    }
                }
                KeyCode::Char('r') => {
                    if owner_mode {
                        refresh.request();
                    } else {
                        reload(one, all, &mut sections, &mut errors, &mut table_state);
                    }
                }
                KeyCode::Enter => {
                    if tree_height == 0 {
                        continue 'interactive;
                    }
                    let Some(&(s, r)) = lines.get(selected) else {
                        continue 'interactive;
                    };
                    let section = &sections[s];
                    let Some(row) = r.map(|r| &section.tree[r]) else {
                        message =
                            format!("{} is a team; select one of its members", section.inst.id);
                        message_team = Some(section.inst.id.clone());
                        continue 'interactive;
                    };
                    match TreeEnter::for_row(row) {
                        Some(TreeEnter::Expand) => {
                            all = true;
                            if owner_mode {
                                refold_sections(&mut sections, all, headers, &mut table_state);
                            } else {
                                reload(one, all, &mut sections, &mut errors, &mut table_state);
                            }
                            continue 'interactive;
                        }
                        Some(TreeEnter::Attach) => {}
                        None => {
                            message = if row.kind == "member" {
                                format!("{} is not running", row.name)
                            } else {
                                format!("{} is a {}; select one of its members", row.name, row.kind)
                            };
                            continue 'interactive;
                        }
                    }
                    let name = row.name.clone();
                    if owner_mode {
                        refresh.stop();
                    }
                    let inst = match address::instance(&row.instance) {
                        Ok(inst) => inst,
                        Err(e) => {
                            message = e;
                            if owner_mode {
                                refresh.request();
                            }
                            continue 'interactive;
                        }
                    };
                    break 'target (inst, name);
                }
                _ => {}
            }
            continue 'interactive;
        };
        restore_interactive(owner_mode);
        let outcome = runtime::attach_and_wait(&inst, &name);
        terminal = match interactive_terminal(owner_mode) {
            Ok(t) => t,
            Err(e) => break Err(format!("cannot restore the screen: {e}")),
        };
        message = match outcome {
            Ok(()) => format!("back from {name}"),
            Err(e) => e,
        };
        if owner_mode {
            refresh.request();
        } else {
            last = Instant::now() - REFRESH;
        }
    };
    refresh.stop();
    restore_interactive(owner_mode);
    result
}

fn interactive_terminal(owner: bool) -> Result<ratatui::DefaultTerminal, String> {
    if owner && !std::io::stdout().is_terminal() {
        return Err("interactive status needs a terminal".into());
    }
    let mut terminal = ratatui::try_init().map_err(|e| {
        restore_interactive(owner);
        format!("cannot start the screen: {e}")
    })?;
    // Alternate-screen entry may leave old terminal contents visible.
    if let Err(e) = terminal.clear().and_then(|()| {
        if owner {
            crossterm::execute!(std::io::stdout(), EnableBracketedPaste)?;
        }
        Ok(())
    }) {
        restore_interactive(owner);
        return Err(format!("cannot set up the screen: {e}"));
    }
    Ok(terminal)
}

fn restore_interactive(owner: bool) {
    if owner {
        let _ = crossterm::execute!(std::io::stdout(), DisableBracketedPaste);
    }
    ratatui::restore();
}

#[cfg(test)]
mod tests {
    #[test]
    fn interactive_frame_distinguishes_the_title_and_keys_from_the_tree() {
        use ratatui::backend::TestBackend;
        use ratatui::style::{Color, Modifier};
        let mut terminal = ratatui::Terminal::new(TestBackend::new(100, 12)).unwrap();
        for colour in [true, false] {
            terminal
                .draw(|f| {
                    super::draw(
                        f,
                        "t",
                        &[],
                        false,
                        &mut super::TableState::default(),
                        "",
                        None,
                        colour,
                        None,
                        Some(false),
                        super::UNIX_EPOCH,
                    );
                })
                .unwrap();
            let screen = terminal.backend().buffer();
            assert_eq!(screen[(0, 2)].symbol(), "╭");
            assert!(screen[(2, 2)].modifier.contains(Modifier::BOLD));
            assert_eq!(screen[(0, 11)].symbol(), "a");
            assert!(screen[(0, 11)].modifier.contains(Modifier::BOLD));
            assert_eq!(screen[(2, 11)].symbol(), "a");
            assert!(!screen[(2, 11)].modifier.contains(Modifier::BOLD));
            if colour {
                let grey = super::rgb(super::tree::palette::FADED);
                assert_eq!(screen[(0, 2)].fg, grey);
                assert_eq!(screen[(2, 11)].fg, grey);
            } else {
                assert!(screen.content.iter().all(|cell| cell.fg == Color::Reset));
            }
        }
    }

    #[test]
    fn clock_is_utc_time_of_day() {
        assert_eq!(super::clock(0), "00:00:00");
        // 2026-11-10 14:02:07 UTC.
        assert_eq!(super::clock(1_794_319_327), "14:02:07");
    }

    #[test]
    fn working_rows_take_the_busy_colour_whatever_the_vendor() {
        for vendor in ["claude", "codex"] {
            let row = super::StatusRow {
                name: "m".into(),
                kind: "member",
                instance: "i".into(),
                team: "t".into(),
                member: None,
                run: None,
                start_id: None,
                role: None,
                vendor: Some(vendor.into()),
                model: None,
                effort: None,
                overrides: Default::default(),
                parent: None,
                restricted_access: false,
                state: "working".into(),
                rule: None,
                blocked_since: None,
                plugins: Vec::new(),
                plugin_member: None,
                activity: None,
                remote_control_url: None,
                detail: None,
                vendor_version: None,
                delivery: None,
                input_unreadable: false,
                verified: None,
                trust_accepted: None,
                worktree: None,
                liveness: None,
                unacked: None,
                running: None,
                expected_running: false,
                start: true,
            };
            let style = super::state_style(&row, true);
            assert_eq!(style.fg, Some(super::rgb(super::tree::palette::BUSY)));
        }
    }
    #[test]
    fn interactive_empty_role_keeps_its_choice_and_creation_state() {
        let role = super::StatusRow {
            name: "worker".into(),
            kind: "role",
            instance: "i".into(),
            team: "t".into(),
            member: None,
            run: None,
            start_id: None,
            role: Some("worker".into()),
            vendor: Some("codex".into()),
            model: Some("example-model".into()),
            effort: Some("medium".into()),
            overrides: crate::overrides::Overrides {
                vendor: Some(crate::team::Vendor::Codex),
                ..Default::default()
            },
            parent: None,
            restricted_access: false,
            state: crate::runtime::ON_DEMAND.into(),
            rule: None,
            blocked_since: None,
            plugins: Vec::new(),
            plugin_member: None,
            activity: None,
            remote_control_url: None,
            detail: None,
            vendor_version: None,
            delivery: None,
            input_unreadable: false,
            verified: None,
            trust_accepted: None,
            worktree: None,
            liveness: None,
            unacked: None,
            running: None,
            expected_running: false,
            start: false,
        };
        let inst = crate::address::Instance {
            id: "i".into(),
            state: crate::state::StateDir::from_root(std::path::Path::new("/example/state/i")),
            record: serde_json::from_value(serde_json::json!({
                "schema": 1, "id": "i", "template": "t", "template_dir": "/example/template",
                "folder": "/example/work", "created_at": "2026-01-01T00:00:00Z", "members": {}
            }))
            .unwrap(),
        };
        let sections = [super::Section::new(inst, "t".into(), vec![role], true)];
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 12)).unwrap();
        terminal
            .draw(|f| {
                super::draw(
                    f,
                    "t",
                    &sections,
                    false,
                    &mut super::TableState::default(),
                    "",
                    None,
                    false,
                    None,
                    Some(true),
                    super::UNIX_EPOCH,
                );
            })
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(screen.contains("Λ example-model medium"), "{screen}");
        assert!(screen.contains(crate::runtime::ON_DEMAND), "{screen}");
    }
}

#[cfg(test)]
mod watch_tests {
    use super::*;
    fn section() -> Section {
        Section::new(
            Instance {
                id: "demo".into(),
                state: crate::state::StateDir::from_root(std::path::Path::new(
                    "/example/state/demo",
                )),
                record: serde_json::from_value(serde_json::json!({
                    "schema":1,"id":"demo","template":"example","template_dir":"/example/template",
                    "folder":"/example/work","created_at":"2026-01-01T00:00:00Z","members":{}
                }))
                .unwrap(),
            },
            "demo".into(),
            vec![crate::graph::layout::tests::row("demo", "lead-abcd", None)],
            false,
        )
    }
    fn other_section() -> Section {
        let mut other = section();
        other.inst.id = "other".into();
        other.header = "other".into();
        other.rows = vec![crate::graph::layout::tests::row("other", "lead-efgh", None)];
        other
    }
    #[test]
    fn tree_keys_wrap_without_selecting_on_the_tree_tab_or_a_single_tree() {
        let sections = [section(), other_section()];
        let mut selected = None;
        let mut messages = false;
        for code in [
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::Char('k'),
            KeyCode::Up,
        ] {
            assert!(watch_key(
                &mut messages,
                &mut selected,
                &sections,
                code,
                KeyModifiers::NONE,
                &mut false,
            ));
            assert!(selected.is_none());
        }
        messages = true;
        for (code, expected) in [
            (KeyCode::Char('j'), "other"),
            (KeyCode::Down, "demo"),
            (KeyCode::Char('k'), "other"),
            (KeyCode::Up, "demo"),
        ] {
            assert!(watch_key(
                &mut messages,
                &mut selected,
                &sections,
                code,
                KeyModifiers::NONE,
                &mut false,
            ));
            assert_eq!(selected.as_deref(), Some(expected));
        }
        for code in [
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::Char('k'),
            KeyCode::Up,
        ] {
            watch_key(
                &mut messages,
                &mut selected,
                &sections[..1],
                code,
                KeyModifiers::NONE,
                &mut false,
            );
            assert_eq!(selected.as_deref(), Some("demo"));
            watch_key(
                &mut messages,
                &mut selected,
                &[],
                code,
                KeyModifiers::NONE,
                &mut false,
            );
        }
    }
    #[test]
    fn selected_tree_survives_reordering_and_falls_back_after_removal() {
        let sections = [section(), other_section()];
        assert_eq!(selected_source(&sections, None).unwrap().inst.id, "demo");
        assert_eq!(
            selected_source(&sections, Some("other")).unwrap().inst.id,
            "other"
        );
        let reordered = [other_section(), section()];
        assert_eq!(
            selected_source(&reordered, Some("other")).unwrap().inst.id,
            "other"
        );
        assert_eq!(
            selected_source(&sections[..1], Some("other"))
                .unwrap()
                .inst
                .id,
            "demo"
        );
        assert!(selected_source(&[], Some("other")).is_none());
    }
    #[test]
    fn messages_header_identifies_the_selected_tree_without_changing_the_tree_tab() {
        let sections = [section(), other_section()];
        let dir = tempfile::tempdir().unwrap();
        let feed =
            crate::graph::feed::Feed::open(crate::bus::layout::StorePaths::from_root(dir.path()))
                .unwrap();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        for (selected, heading) in [
            (None, "tree 1/2 · demo"),
            (Some("other"), "tree 2/2 · other"),
        ] {
            terminal
                .draw(|f| {
                    watch_draw(
                        f,
                        &sections,
                        true,
                        true,
                        selected,
                        Some(&feed),
                        &mut crate::graph::layout::Motion::default(),
                        Duration::ZERO,
                        ["", ""],
                        UNIX_EPOCH,
                        false,
                    )
                })
                .unwrap();
            let lines: Vec<String> = terminal
                .backend()
                .buffer()
                .content
                .chunks(80)
                .map(|row| row.iter().map(|c| c.symbol()).collect())
                .collect();
            assert_eq!(lines[1].trim_end(), heading);
            assert!(lines[23].starts_with("j/k tree · Tab tree · q quit · refreshed"));
            println!("two-tree messages 80x24:\n{}", lines.join("\n"));
        }
    }
    #[test]
    fn watch_keeps_the_latest_route_visible_after_the_flights_end() {
        let mut section = section();
        for name in ["alpha-abcd", "beta-abcd", "gamma-abcd"] {
            section.rows.push(crate::graph::layout::tests::row(
                "demo",
                name,
                Some("lead-abcd"),
            ));
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::bus::layout::StorePaths::from_root(dir.path());
        let mut feed = crate::graph::feed::Feed::open(paths.clone()).unwrap();
        let record = crate::bus::record::Record {
            schema: crate::bus::SCHEMA,
            id: "m1".into(),
            seq: 1,
            from: "demo/gamma-abcd".into(),
            to: "demo/beta-abcd".into(),
            at: "2026-01-01T00:00:00.000Z".into(),
            ack_required: false,
            body: "PRIVATE-MARKER-7f49".into(),
            reply_to: vec![],
        };
        crate::bus::fsx::write_new(
            &paths.settled_record(1),
            &serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        feed.poll(Duration::ZERO).unwrap();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        for milliseconds in [1980, 9000] {
            terminal
                .draw(|f| {
                    watch_draw(
                        f,
                        std::slice::from_ref(&section),
                        false,
                        true,
                        Some("demo"),
                        Some(&feed),
                        &mut crate::graph::layout::Motion::default(),
                        Duration::from_millis(milliseconds),
                        ["", ""],
                        UNIX_EPOCH,
                        false,
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let graph: String = buffer.content[160..1600]
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(graph.contains("m1") && graph.contains('→'), "{graph}");
            let lines: Vec<String> = buffer
                .content
                .chunks(80)
                .map(|row| row.iter().map(|c| c.symbol()).collect())
                .collect();
            assert!(!lines.join("\n").contains(&record.body));
            println!("watch at {milliseconds}ms 80x24:\n{}", lines.join("\n"));
        }
    }
    #[test]
    fn grouped_watch_shows_only_eligible_team_box_titles() {
        let mut section = section();
        section.rows = crate::graph::layout::tests::grouped_rows();
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::bus::layout::StorePaths::from_root(dir.path());
        let record = crate::bus::record::Record {
            schema: crate::bus::SCHEMA,
            id: "m1".into(),
            seq: 1,
            from: "external:owner".into(),
            to: "demo/lead-root".into(),
            at: "2026-01-01T00:00:00.000Z".into(),
            ack_required: false,
            body: "PRIVATE-MARKER-7f49".into(),
            reply_to: vec![],
        };
        crate::bus::fsx::write_new(
            &paths.settled_record(1),
            &serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let feed = crate::graph::feed::Feed::open(paths).unwrap();
        for (w, h) in [(80, 24), (160, 48)] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| {
                    watch_draw(
                        f,
                        std::slice::from_ref(&section),
                        false,
                        true,
                        Some("demo"),
                        Some(&feed),
                        &mut crate::graph::layout::Motion::default(),
                        Duration::ZERO,
                        ["", ""],
                        UNIX_EPOCH,
                        false,
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let lines: Vec<String> = buffer
                .content
                .chunks(w as usize)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect())
                .collect();
            let text = lines.join("\n");
            assert!(
                text.contains("╭dev-build") && text.contains("╭dev-rank"),
                "{text}"
            );
            assert!(!text.contains("dev-search─"), "{text}");
            for label in ["dev-search", "dev-build", "dev-rank"] {
                assert!(text.contains(label), "missing {label}: {text}");
            }
            assert!(!text.contains(&record.body));
            println!("grouped messages {w}x{h}:\n{text}");
        }
    }
    #[test]
    fn selected_team_without_a_feed_shows_the_follower_error() {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|f| {
                watch_draw(
                    f,
                    &[section()],
                    false,
                    true,
                    None,
                    None,
                    &mut crate::graph::layout::Motion::default(),
                    Duration::ZERO,
                    ["", "cannot follow; repair the message store"],
                    UNIX_EPOCH,
                    false,
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let graph: String = buffer.content[160..1840]
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(graph.contains("cannot follow"), "{graph}");
        let footer: String = buffer.content[1840..].iter().map(|c| c.symbol()).collect();
        assert!(footer.contains("cannot follow") && !footer.contains("refreshed"));
    }
    #[test]
    fn tab_switch_preserves_the_shared_tree_renderer_without_selection() {
        let mut tab = false;
        assert!(watch_key(
            &mut tab,
            &mut None,
            &[],
            KeyCode::Tab,
            KeyModifiers::NONE,
            &mut false,
        ));
        assert!(tab);
        assert!(watch_key(
            &mut tab,
            &mut None,
            &[],
            KeyCode::Tab,
            KeyModifiers::NONE,
            &mut false,
        ));
        assert!(!tab);
        assert!(!watch_key(
            &mut tab,
            &mut None,
            &[],
            KeyCode::Char('q'),
            KeyModifiers::NONE,
            &mut false,
        ));
        assert!(!watch_key(
            &mut tab,
            &mut None,
            &[],
            KeyCode::Esc,
            KeyModifiers::NONE,
            &mut false,
        ));
        assert!(!watch_key(
            &mut tab,
            &mut None,
            &[],
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            &mut false,
        ));
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::bus::layout::StorePaths::from_root(dir.path());
        let mut feed = crate::graph::feed::Feed::open(paths.clone()).unwrap();
        let record = crate::bus::record::Record {
            schema: crate::bus::SCHEMA,
            id: "m1".into(),
            seq: 1,
            from: "external:owner".into(),
            to: "demo/lead-abcd".into(),
            at: "2026-01-01T00:00:00.000Z".into(),
            ack_required: true,
            reply_to: vec![],
            body: "PRIVATE-MARKER-7f49".into(),
        };
        crate::bus::fsx::write_new(&paths.open_record(1), &serde_json::to_vec(&record).unwrap())
            .unwrap();
        feed.poll(Duration::ZERO).unwrap();
        let mut sections = vec![section()];
        sections[0].rows[0].state = "working".into();
        sections[0].tree = sections[0].rows.clone();
        let mut tree = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut watch = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        tree.draw(|f| {
            draw(
                f,
                "teams",
                &sections,
                true,
                &mut TableState::default(),
                "",
                None,
                true,
                Some(1),
                None,
                UNIX_EPOCH,
            );
        })
        .unwrap();
        watch
            .draw(|f| {
                watch_draw(
                    f,
                    &sections,
                    true,
                    false,
                    None,
                    Some(&feed),
                    &mut crate::graph::layout::Motion::default(),
                    SPIN_INTERVAL,
                    ["", ""],
                    UNIX_EPOCH,
                    false,
                )
            })
            .unwrap();
        let a = tree.backend().buffer();
        let b = watch.backend().buffer();
        for y in 2..22 {
            for x in 0..80 {
                assert_eq!(a[(x, y)], b[(x, y)]);
            }
        }
        let footer = b
            .content
            .chunks(80)
            .last()
            .unwrap()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(
            footer.contains("Tab messages")
                && footer.trim_end().ends_with("refreshed 00:00:00 UTC"),
            "{footer}"
        );
        watch
            .draw(|f| {
                watch_draw(
                    f,
                    &sections,
                    true,
                    true,
                    None,
                    Some(&feed),
                    &mut crate::graph::layout::Motion::default(),
                    Duration::ZERO,
                    ["", ""],
                    UNIX_EPOCH,
                    false,
                )
            })
            .unwrap();
        let text = watch
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(text.contains("waiting") && text.contains("m1"));
        assert!(!text.contains(&record.body));
        assert!(
            text.contains("Tab tree") && text.contains("refreshed 00:00:00 UTC"),
            "{text}"
        );
    }
    #[test]
    fn empty_registry_and_refresh_errors_stay_visible() {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|f| {
                watch_draw(
                    f,
                    &[],
                    true,
                    true,
                    None,
                    None,
                    &mut crate::graph::layout::Motion::default(),
                    Duration::ZERO,
                    ["cannot refresh; check the registry", ""],
                    UNIX_EPOCH,
                    false,
                )
            })
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(text.contains("there are no teams"));
        assert!(text.contains("cannot refresh"));
        for (w, h) in [(1, 1), (2, 3), (10, 6)] {
            terminal.resize(Rect::new(0, 0, w, h)).unwrap();
            terminal
                .draw(|f| {
                    watch_draw(
                        f,
                        &[],
                        true,
                        true,
                        None,
                        None,
                        &mut crate::graph::layout::Motion::default(),
                        Duration::ZERO,
                        ["", ""],
                        UNIX_EPOCH,
                        false,
                    )
                })
                .unwrap();
        }
    }
}

#[cfg(test)]
mod fold_tests {
    use super::*;
    use crate::graph::layout::tests::row;
    use ratatui::{Terminal, backend::TestBackend};

    fn status(
        instance: &str,
        name: &str,
        parent: Option<&str>,
        kind: &'static str,
        state: &str,
    ) -> StatusRow {
        StatusRow {
            kind,
            state: state.into(),
            ..row(instance, name, parent)
        }
    }

    fn fixture() -> Vec<StatusRow> {
        let lead = Some("lead-root");
        let build = "demo/build";
        let archive = "demo/archive";
        let busy = Some("lead-build");
        let mut team = status(build, "build", Some("demo/lead-root"), "team", "running");
        team.running = Some(1);
        let mut worker = status(build, "worker-a", busy, "member", "stopped");
        worker.unacked = Some(3);
        let mut reviewer = status("demo", "reviewer", lead, "role", runtime::ON_DEMAND);
        reviewer.overrides.vendor = Some(crate::team::Vendor::Codex);
        let mut scout = status("demo", "scout", lead, "role", runtime::NOT_STARTING);
        scout.start = false;
        vec![
            row("demo", "lead-root", None),
            team,
            status(build, "lead-build", Some(build), "member", "working"),
            worker,
            status(build, "worker-b", busy, "member", "stopped"),
            status(build, "worker-c", busy, "member", "not started"),
            status(
                archive,
                "archive",
                Some("demo/lead-root"),
                "team",
                "stopped",
            ),
            status(archive, "lead-archive", Some(archive), "member", "stopped"),
            status(
                archive,
                "exporter",
                Some("lead-archive"),
                "member",
                "stopped",
            ),
            reviewer,
            status("demo", "planner", lead, "role", "not created (start: true)"),
            scout,
        ]
    }

    fn section(rows: Vec<StatusRow>, all: bool) -> Section {
        let inst = Instance {
            id: "demo".into(),
            state: crate::state::StateDir::from_root(std::path::Path::new("/example/state/demo")),
            record: serde_json::from_value(serde_json::json!({
                "schema": 1, "id": "demo", "template": "example", "template_dir": "/example/template",
                "folder": "/example/work", "created_at": "2026-01-01T00:00:00Z", "members": {}
            })).unwrap(),
        };
        Section::new(inst, "demo  folder /example/work".into(), rows, all)
    }

    pub(super) fn paint(
        terminal: &mut Terminal<TestBackend>,
        draw: impl FnOnce(&mut ratatui::Frame),
    ) -> String {
        terminal.draw(draw).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn owner_tree_shows_position_only_when_rows_overflow_and_the_cue_fits() {
        use ratatui::style::Color;

        let colours = RootColours::from_paths(["bridges", "roads"]);
        let team = "roads/west/upper-deck-inspection";
        let mut member = status(team, "crew-oak", None, "member", "idle");
        let plain = [section(vec![member.clone()], true)];
        member.state = "blocked".into();
        member.rule = Some("trust-dialog".into());
        member.detail = Some(
            "waiting at folder trust: delivery blocked because another inspection report is still waiting in the input box"
                .into(),
        );
        let wrapped = [section(vec![member], true)];
        let cue = format!("{team}/crew-oak · row 2/2");
        let mut terminal = Terminal::new(TestBackend::new(60, 4)).unwrap();
        let mut render = |sections: &[Section], width, height, selected, owner| {
            terminal.backend_mut().resize(width, height);
            let screen = paint(&mut terminal, |frame| {
                let mut area = frame.area();
                let pane = if owner {
                    area.height = area.height.saturating_sub(1);
                    TreePane::Open {
                        rule: Rect::new(area.x, area.bottom(), area.width, height - area.height),
                        title: "Activity · UTC",
                        colours: &colours,
                    }
                } else {
                    TreePane::Boxed("Tree")
                };
                draw_tree(
                    frame,
                    area,
                    pane,
                    sections,
                    &entries(sections, true),
                    &mut TableState::default().with_selected(selected),
                    None,
                    true,
                    None,
                    UNIX_EPOCH,
                );
            });
            let bottom = screen.lines().last().unwrap();
            let buffer = terminal.backend().buffer();
            if let Some(byte) = bottom.find("row ") {
                let x = Span::raw(&bottom[..byte]).width() as u16;
                let cell = &buffer[(x, height - 1)];
                assert_eq!(cell.fg, Color::Reset, "{screen}");
                assert_eq!(cell.modifier, Modifier::empty(), "{screen}");
            }
            if let Some(byte) = bottom.find(&cue) {
                let start = Span::raw(&bottom[..byte]).width() as u16;
                for (offset, glyph) in cue.chars().enumerate() {
                    let fg = if offset < "roads".len() {
                        Color::Indexed(214)
                    } else {
                        Color::Reset
                    };
                    assert_eq!(
                        buffer[(start + offset as u16, height - 1)].fg,
                        fg,
                        "cue cell {offset} ({glyph:?}): {screen}"
                    );
                }
            }
            screen
        };
        let address = format!("{cue} ─");
        for (sections, height) in [(&plain, 2), (&wrapped, 3)] {
            let overflow = render(sections, 80, height, Some(1), true);
            assert!(overflow.ends_with(&address), "{overflow}");
        }
        for no_cue in [
            render(&plain, 60, 3, Some(1), true),
            render(&plain, 60, 3, Some(1), false),
            render(&plain, 60, 2, None, true),
            render(&plain, 9, 2, Some(1), true),
            render(&plain, 60, 1, Some(1), true),
            render(&plain, 1, 1, Some(1), true),
        ] {
            assert!(!no_cue.contains("row "), "{no_cue}");
        }
        let shortened = render(&plain, 44, 2, Some(1), true);
        assert!(
            shortened.ends_with("/crew-oak · row 2/2 ─") && shortened.contains('…'),
            "{shortened}"
        );
        let address_fits = render(&plain, 41, 2, Some(1), true);
        assert!(
            address_fits.ends_with(" …/crew-oak · row 2/2 ─"),
            "{address_fits}"
        );
        let address_omitted = render(&plain, 40, 2, Some(1), true);
        assert!(
            address_omitted.ends_with("─ row 2/2 ─"),
            "{address_omitted}"
        );
        let count = render(&plain, 10, 2, Some(1), true);
        assert!(count.ends_with(" row 2/2 ─"), "{count}");
        let header = render(&plain, 60, 2, Some(0), true);
        assert!(header.ends_with("─ row 1/2 ─"), "{header}");
        let folded = [section(
            vec![
                status(team, "crew-oak", None, "member", "idle"),
                status(team, "scout", Some("crew-oak"), "member", "stopped"),
            ],
            false,
        )];
        let fold = render(&folded, 60, 3, Some(2), true);
        assert!(
            fold.contains("1 stopped") && fold.ends_with("─ row 3/3 ─"),
            "{fold}"
        );
    }

    #[test]
    fn tree_paging_keeps_a_wrapped_block_just_beyond_the_first_page_in_view() {
        use console::Movement::{HalfPage, Page};

        let first = section(
            (0..4)
                .map(|i| status("demo", &format!("watch-{i}"), None, "member", "idle"))
                .collect(),
            true,
        );
        let mut blocked = status("demo", "crew-oak", None, "member", "blocked");
        blocked.rule = Some("trust-dialog".into());
        blocked.detail = Some(
            "waiting at folder trust: `brg attach demo/crew-oak`; delivery blocked since 03:00Z: input box busy while the previous request is still waiting"
                .into(),
        );
        blocked.blocked_since = Some("2026-01-01T12:34:56Z".into());
        let mut rows = vec![blocked];
        rows.extend((0..8).map(|i| status("demo", &format!("worker-{i}"), None, "member", "idle")));
        let mut second = section(rows, true);
        second.header = "East depot".into();
        let sections = [first, second];
        let lines = entries(&sections, true);
        let mut state = TableState::default().with_selected(Some(0));
        let mut terminal = Terminal::new(TestBackend::new(60, 7)).unwrap();
        let (mut height, mut rows) = (0, Vec::new());
        let mut press = |terminal: &mut Terminal<TestBackend>,
                         movement: Option<console::Movement>| {
            if let Some(movement) = movement {
                state.select(Some(movement.tree_target(
                    state.selected().unwrap(),
                    height,
                    &rows,
                )));
            }
            paint(terminal, |frame| {
                let mut area = frame.area();
                area.height = area.height.saturating_sub(1);
                let pane = TreePane::Open {
                    rule: Rect::new(area.x, area.bottom(), area.width, 1),
                    title: "Activity hidden",
                    colours: &RootColours::default(),
                };
                (height, rows) = draw_tree(
                    frame, area, pane, &sections, &lines, &mut state, None, false, None, UNIX_EPOCH,
                );
            })
        };
        let first = press(&mut terminal, None);
        assert!(
            first.contains("East depot") && !first.contains("crew-oak"),
            "{first}"
        );
        let boundary = press(&mut terminal, Some(Page(1)));
        assert!(
            boundary.contains("> East depot") && boundary.ends_with("─ row 6/15 ─"),
            "{boundary}"
        );
        let next = press(&mut terminal, Some(Page(1)));
        assert!(
            next.contains("East depot")
                && next.contains("delivery blocked since")
                && next.contains("previous request is still waiting")
                && !next.contains("brg attach")
                && next.ends_with("demo/worker-1 · row 9/15 ─"),
            "{next}"
        );
        let back = press(&mut terminal, Some(Page(-1)));
        assert!(back.contains("> East depot"), "{back}");
        let crew_selected = |text: &str| {
            text.lines()
                .any(|line| line.starts_with("> ") && line.contains("crew-oak"))
        };
        let half = press(&mut terminal, Some(HalfPage(1)));
        assert!(
            crew_selected(&half) && half.ends_with("demo/crew-oak · row 7/15 ─"),
            "{half}"
        );
        let back = press(&mut terminal, Some(HalfPage(-1)));
        assert!(back.contains("> East depot"), "{back}");

        terminal.backend_mut().resize(60, 2);
        press(&mut terminal, None);
        let single = press(&mut terminal, Some(Page(1)));
        assert!(crew_selected(&single), "{single}");
        let back = press(&mut terminal, Some(Page(-1)));
        assert!(back.contains("> East depot"), "{back}");

        terminal.backend_mut().resize(60, 1);
        press(&mut terminal, None);
        press(&mut terminal, Some(console::Movement::First));
        terminal.backend_mut().resize(60, 7);
        let restored = press(&mut terminal, None);
        assert!(restored.contains("> East depot"), "{restored}");
        press(&mut terminal, Some(console::Movement::First));
        let equal_rows = press(&mut terminal, Some(HalfPage(1)));
        assert!(
            equal_rows
                .lines()
                .any(|line| line.starts_with("> ") && line.contains("watch-2")),
            "{equal_rows}"
        );
    }

    #[test]
    fn blocked_tree_details_stay_plain_while_the_state_and_selection_stand_out() {
        let mut blocked = status("demo", "reviewer", Some("lead"), "member", "blocked");
        blocked.vendor = Some("codex".into());
        blocked.model = Some("example-model".into());
        blocked.restricted_access = true;
        blocked.rule = Some("trust-dialog".into());
        blocked.detail = Some(
            "waiting at folder trust: `brg attach demo/reviewer`; delivery blocked since 03:00Z: input box busy"
                .into(),
        );
        blocked.blocked_since = Some("2026-01-01T12:34:56.789Z".into());
        let mut worker = status("demo", "worker", Some("lead"), "member", "gate-inactive");
        worker.detail = Some("gate not active: gets no input".into());
        let mut plugin = status("demo", "calendar", None, "plugin", "exited");
        plugin.plugin_member = Some("reviewer".into());
        let section = section(
            vec![row("demo", "lead", None), blocked, worker, plugin],
            false,
        );
        for (width, height, expected) in [
            (
                120,
                36,
                include_str!("../tests/fixtures/status/blocked-120x36.txt"),
            ),
            (
                60,
                24,
                include_str!("../tests/fixtures/status/blocked-60x24.txt"),
            ),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for colour in [true, false] {
                for selected in [true, false] {
                    let rendered = paint(&mut terminal, |frame| {
                        draw(
                            frame,
                            &section.header,
                            std::slice::from_ref(&section),
                            false,
                            &mut TableState::default().with_selected(Some(usize::from(selected))),
                            "",
                            None,
                            colour,
                            None,
                            Some(false),
                            parse_utc("2026-01-01T12:55:00Z").unwrap(),
                        );
                    });
                    let buffer = terminal.backend().buffer();
                    let selection = if selected {
                        Modifier::REVERSED
                    } else {
                        Modifier::empty()
                    };
                    let alert = tone_style(tree::Tone::Alert, colour)
                        .fg
                        .unwrap_or(Color::Reset);
                    let label = if width == 60 {
                        "blocked (folder trust)"
                    } else {
                        "blocked (folder trust) 20m"
                    };
                    let (y, prefix) = rendered
                        .lines()
                        .enumerate()
                        .find_map(|(y, line)| {
                            line.split_once(label).map(|(prefix, _)| (y as u16, prefix))
                        })
                        .unwrap_or_else(|| panic!("missing {label}: {rendered}"));
                    let mark = prefix.split_once("? reviewer").unwrap().0;
                    assert_eq!(prefix.starts_with("│>"), selected, "{prefix}");
                    assert_eq!(buffer[(Span::raw(mark).width() as u16, y)].fg, alert);
                    let chip = &buffer[(Span::raw(prefix).width() as u16, y)];
                    assert_eq!(chip.fg, alert, "{prefix}");
                    assert_eq!(
                        chip.modifier,
                        if colour {
                            Modifier::BOLD | Modifier::REVERSED
                        } else {
                            selection
                        },
                        "{prefix}"
                    );
                    let name_x = Span::raw(prefix.split_once("reviewer").unwrap().0).width() as u16;
                    for repeat in [
                        "waiting at folder trust",
                        "brg attach",
                        "blocked since 2026",
                    ] {
                        assert!(!rendered.contains(repeat), "{rendered}");
                    }
                    for detail in ["restricted", "delivery blocked since"] {
                        let (y, prefix) = rendered
                            .lines()
                            .enumerate()
                            .find_map(|(y, line)| {
                                line.split_once(detail).map(|(prefix, _)| (y, prefix))
                            })
                            .unwrap_or_else(|| panic!("missing {detail}: {rendered}"));
                        let cell = &buffer[(Span::raw(prefix).width() as u16, y as u16)];
                        assert_eq!(Span::raw(prefix).width() as u16, name_x, "{rendered}");
                        assert_eq!(cell.fg, Color::Reset, "{detail}");
                        assert_eq!(cell.bg, Color::Reset, "{detail}");
                        assert_eq!(cell.modifier, selection, "{detail}");
                    }
                    let row = rendered.lines().nth(y as usize).unwrap();
                    if width == 60 {
                        let (_, after_label) = row.split_once(label).unwrap();
                        assert!(after_label.trim_start().starts_with('Λ'), "{row}");
                    }
                    let (before_plugin, plugin_text) = row.split_once("calendar:").unwrap();
                    let plugin_x = Span::raw(before_plugin).width() as u16;
                    assert_eq!(buffer[(plugin_x, y)].fg, alert, "{row}");
                    if width == 120 {
                        assert!(plugin_text.starts_with(" exited]"), "{row}");
                    }
                    assert!(
                        rendered
                            .lines()
                            .any(|line| { line.contains("worker") && line.contains("gate not a") }),
                        "{rendered}"
                    );
                    if colour && selected {
                        let stripped = rendered
                            .lines()
                            .map(str::trim_end)
                            .collect::<Vec<_>>()
                            .join("\n");
                        assert_eq!(stripped, expected.trim_end());
                    }
                }
            }
        }
    }

    fn watch_frame(section: &Section, messages: bool, all: bool) -> String {
        paint(
            &mut Terminal::new(TestBackend::new(100, 24)).unwrap(),
            |frame| {
                watch_draw(
                    frame,
                    std::slice::from_ref(section),
                    false,
                    messages,
                    None,
                    None,
                    &mut crate::graph::layout::Motion::default(),
                    Duration::ZERO,
                    ["", ""],
                    UNIX_EPOCH,
                    all,
                );
            },
        )
    }

    #[test]
    fn blocked_watch_keeps_the_full_attach_command_at_narrow_widths() {
        let mut lead = row("demo", "lead", None);
        lead.vendor = Some("claude".into());
        let instance = "demo/bridges-east/deck-repairs/inspection-team";
        let mut blocked = status(
            instance,
            "crew-willow",
            Some("demo/lead"),
            "member",
            "blocked",
        );
        blocked.vendor = Some("claude".into());
        blocked.rule = Some("add-dir-dialog".into());
        blocked.blocked_since = Some("2026-01-01T11:59:43Z".into());
        let (prompt, command) = runtime::block_prompt(&blocked);
        blocked.detail = Some(format!("waiting at {prompt}: `{command}`"));
        let section = section(vec![lead, blocked], false);
        for width in [60, 200] {
            let rendered = paint(
                &mut Terminal::new(TestBackend::new(width, 24)).unwrap(),
                |frame| {
                    watch_draw(
                        frame,
                        std::slice::from_ref(&section),
                        false,
                        false,
                        None,
                        None,
                        &mut crate::graph::layout::Motion::default(),
                        Duration::ZERO,
                        ["", ""],
                        parse_utc("2026-01-01T12:00:00Z").unwrap(),
                        false,
                    );
                },
            );
            let mut lines = rendered.lines();
            let member = lines.find(|line| line.contains("? crew-willow")).unwrap();
            assert!(member.contains("blocked (new folder) 17s"), "{rendered}");
            let (before_name, _) = member.split_once("crew-willow").unwrap();
            let name_x = Span::raw(before_name).width();
            let continuation = lines
                .take_while(|line| {
                    line.starts_with('│') && !line.trim_matches('│').trim().is_empty()
                })
                .map(|line| {
                    let text = line.trim_start_matches('│');
                    assert_eq!(1 + text.len() - text.trim_start().len(), name_x);
                    text.trim_matches('│').trim()
                })
                .collect::<Vec<_>>();
            assert_eq!(continuation.concat(), command, "{rendered}");
            assert_eq!(continuation.len(), if width == 60 { 2 } else { 1 });
        }
    }

    fn blocked_frame(
        section: &Section,
        width: u16,
        selected: Option<usize>,
        now: SystemTime,
    ) -> String {
        paint(
            &mut Terminal::new(TestBackend::new(width, 16)).unwrap(),
            |frame| {
                let sections = std::slice::from_ref(section);
                if let Some(selected) = selected {
                    draw(
                        frame,
                        &section.header,
                        sections,
                        false,
                        &mut TableState::default().with_selected(Some(selected)),
                        "",
                        None,
                        true,
                        None,
                        Some(false),
                        now,
                    );
                } else {
                    watch_draw(
                        frame,
                        sections,
                        false,
                        false,
                        None,
                        None,
                        &mut crate::graph::layout::Motion::default(),
                        Duration::ZERO,
                        ["", ""],
                        now,
                        false,
                    );
                }
            },
        )
    }

    #[test]
    fn blocked_tree_and_watch_keep_prompt_information_missing_from_the_state() {
        let now = parse_utc("2026-01-01T12:00:00Z").unwrap();
        for (rule, expected) in [
            ("permission-dialog", "waiting at permission-dialog"),
            (
                "repository-trust-dialog",
                "waiting at folder trust for the whole repository",
            ),
        ] {
            let mut blocked = status("demo", "oak", None, "member", "blocked");
            blocked.rule = Some(rule.into());
            blocked.blocked_since = Some("2026-01-01T11:40:00Z".into());
            blocked.restricted_access = true;
            blocked.unacked = Some(2);
            let (prompt, command) = runtime::block_prompt(&blocked);
            blocked.detail = Some(format!("waiting at {prompt}: `{command}`"));
            let section = section(vec![blocked], false);
            for selected in [Some(0), None] {
                let rendered = blocked_frame(&section, 60, selected, now);
                let mut lines = rendered.lines();
                let member = lines.find(|line| line.contains("? oak")).unwrap();
                assert_eq!(member.starts_with("│>"), selected.is_some());
                let name_x = Span::raw(member.split_once("oak").unwrap().0).width();
                let details = lines
                    .take_while(|line| line.starts_with('│'))
                    .map(|line| line.trim_matches('│').trim())
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>();
                let mut wanted = vec!["restricted", expected];
                if selected.is_none() {
                    wanted.push(&command);
                }
                wanted.push("2 unacked");
                assert_eq!(details, wanted, "{rendered}");
                let aligned = rendered
                    .lines()
                    .find_map(|line| line.split_once(expected))
                    .unwrap()
                    .0;
                assert_eq!(Span::raw(aligned).width(), name_x, "{rendered}");
            }
        }
    }

    #[test]
    fn blocked_tree_wraps_wide_diagnostics_without_losing_text_at_the_border() {
        let mut blocked = status("demo", "crew-oak", None, "member", "blocked");
        blocked.rule = Some("trust-dialog".into());
        let reason =
            "入力欄が使用中です。前の依頼がまだ待機中です。入力欄が使用中です。確認してください。";
        let diagnostic = format!("delivery blocked since 03:00Z: {reason}");
        blocked.detail = Some(format!(
            "waiting at folder trust: `brg attach demo/crew-oak`; {diagnostic}"
        ));
        let rendered = blocked_frame(&section(vec![blocked], false), 40, Some(0), UNIX_EPOCH);
        let lines = rendered
            .lines()
            .skip_while(|line| !line.contains("delivery blocked since"))
            .take_while(|line| line.starts_with('│') && !line.trim_matches('│').trim().is_empty())
            .collect::<Vec<_>>();
        assert!(lines.len() > 1, "{rendered}");
        assert!(lines.iter().all(|line| line.ends_with('│')), "{rendered}");
        // TestBackend represents each trailing cell of a wide glyph as a space.
        let visible = lines.concat().replace(['│', ' '], "");
        assert_eq!(visible, diagnostic.replace(' ', ""), "{rendered}");
    }

    #[test]
    fn blocked_tree_omits_partial_ages_to_keep_long_member_names_and_inline_details() {
        let now = parse_utc("2026-01-01T12:00:00Z").unwrap();
        for elapsed in [20 * 60, 1000 * 86400] {
            let mut lead = status("demo", "lead", None, "member", "idle");
            lead.unacked = Some(2);
            let mut blocked = status(
                "demo",
                "crossing-inspection-crew",
                Some("lead"),
                "member",
                "blocked",
            );
            blocked.rule = Some("trust-dialog".into());
            blocked.blocked_since = Some(crate::bus::time::format_utc(
                now - Duration::from_secs(elapsed),
            ));
            let rendered = blocked_frame(&section(vec![lead, blocked], false), 60, Some(1), now);
            assert!(
                rendered.lines().any(|line| {
                    line.starts_with("│>")
                        && line.contains("? crossing-")
                        && line
                            .trim_end_matches('│')
                            .trim_end()
                            .ends_with("blocked (folder trust)")
                }),
                "{rendered}"
            );
            assert!(rendered.contains("2 unacked"), "{rendered}");
        }
    }

    #[test]
    fn blocked_tree_keeps_following_columns_still_as_the_age_grows() {
        let now = parse_utc("2026-01-01T12:00:00Z").unwrap();
        for width in [120, 60, 57] {
            let mut positions = None;
            for (elapsed, age) in [(9, "9s"), (10, "10s"), (100 * 86400, "100d")] {
                let mut blocked = status("demo", "crew-oak", None, "member", "blocked");
                blocked.rule = Some("trust-dialog".into());
                blocked.blocked_since = Some(crate::bus::time::format_utc(
                    now - Duration::from_secs(elapsed),
                ));
                let mut worker = status("demo", "crew-ash", None, "member", "gate-inactive");
                worker.detail = Some("gate not active: gets no input".into());
                let rendered =
                    blocked_frame(&section(vec![blocked, worker], false), width, Some(0), now);
                let member = rendered
                    .lines()
                    .find(|line| line.contains("? crew-oak"))
                    .unwrap();
                let worker = rendered
                    .lines()
                    .find(|line| line.contains("! crew-ash"))
                    .unwrap();
                let (state, _) = member
                    .split_once(" -")
                    .unwrap_or_else(|| panic!("{rendered}"));
                if width == 57 {
                    assert!(
                        state.trim_end().ends_with("blocked (folder trust)"),
                        "{rendered}"
                    );
                } else {
                    assert!(
                        state
                            .trim_end()
                            .ends_with(&format!("blocked (folder trust) {age}")),
                        "{rendered}"
                    );
                }
                let (before_detail, _) = worker
                    .split_once("gate not a")
                    .unwrap_or_else(|| panic!("{rendered}"));
                let columns = (Span::raw(state).width(), Span::raw(before_detail).width());
                assert_eq!(*positions.get_or_insert(columns), columns, "{rendered}");
            }
        }
    }

    #[test]
    fn narrow_tree_keeps_member_marks_and_names_visible_beside_a_block() {
        let mut blocked = status("demo", "oak", None, "member", "blocked");
        blocked.rule = Some("trust-dialog".into());
        blocked.blocked_since = Some("2026-01-01T12:00:00Z".into());
        let mut worker = status("demo", "ash", None, "member", "gate-inactive");
        worker.detail = Some("gate not active: gets no input".into());
        let section = section(vec![blocked, worker], false);
        let rendered = paint(
            &mut Terminal::new(TestBackend::new(36, 16)).unwrap(),
            |frame| {
                draw(
                    frame,
                    &section.header,
                    std::slice::from_ref(&section),
                    false,
                    &mut TableState::default().with_selected(Some(1)),
                    "",
                    None,
                    false,
                    None,
                    Some(false),
                    parse_utc("2026-01-01T12:20:00Z").unwrap(),
                );
            },
        );
        assert!(
            rendered.lines().any(|line| line.starts_with("│>")
                && line.contains("? oak")
                && line.contains("blocked")),
            "{rendered}"
        );
        assert!(
            rendered
                .lines()
                .any(|line| line.contains("! ash") && line.contains("gate no")),
            "{rendered}"
        );
    }

    #[test]
    fn blocked_tree_keeps_unknown_and_capped_observation_ages_visible() {
        let now = parse_utc("2026-01-01T12:00:00Z").unwrap();
        let days = |days: u64| Duration::from_secs(days * 86400);
        let ages = [
            ("new", Some(now + Duration::from_secs(1)), "?"),
            ("recent", Some(now - Duration::from_secs(10800)), "3h"),
            ("older", Some(now - days(999)), "999d"),
            ("oldest", Some(now - days(1000)), "999+"),
            ("invalid", None, "?"),
            ("missing", None, "?"),
        ];
        let rows: Vec<_> = ages
            .iter()
            .map(|&(name, since, _)| {
                let mut row = status("demo", name, None, "member", "blocked");
                row.rule = Some("trust-dialog".into());
                row.blocked_since = if name == "invalid" {
                    Some("invalid time".into())
                } else {
                    since.map(crate::bus::time::format_utc)
                };
                row
            })
            .collect();
        let rendered = paint(
            &mut Terminal::new(TestBackend::new(60, 24)).unwrap(),
            |frame| {
                let section = section(rows, false);
                draw(
                    frame,
                    &section.header,
                    std::slice::from_ref(&section),
                    false,
                    &mut TableState::default().with_selected(Some(0)),
                    "",
                    None,
                    false,
                    None,
                    Some(false),
                    now,
                );
            },
        );
        for (name, _, age) in ages {
            assert!(
                rendered.lines().any(|line| {
                    line.contains(&format!("? {name} "))
                        && line.contains(&format!("blocked (folder trust) {age}"))
                }),
                "{name} should show {age}: {rendered}"
            );
        }
    }

    #[test]
    fn fold_defaults_to_counting_only_the_first_hidden_row_of_each_branch() {
        let screen = watch_frame(&section(fixture(), false), false, false);
        for line in [
            "│└─ · lead-root",
            "│   │     └─ ▸ 2 stopped · 1 not started",
            "│   └─ ▸ 1 stopped team · 1 on demand · 1 not created",
            "3 unacked",
        ] {
            assert!(screen.contains(line), "missing {line:?}:\n{screen}");
        }
        for hidden in [
            "worker-a", "worker-b", "worker-c", "archive", "exporter", "reviewer", "planner",
            "scout",
        ] {
            assert!(!screen.contains(hidden), "visible {hidden:?}:\n{screen}");
        }
        let mut rows = fixture();
        rows.push(status("demo", "spare-root", None, "member", "stopped"));
        let screen = watch_frame(&section(rows, false), false, false);
        let line = "│└─ ▸ 1 stopped";
        assert!(
            screen
                .lines()
                .any(|row| row.trim_end_matches('│').trim_end() == line),
            "{screen}"
        );
    }

    #[test]
    fn a_process_without_members_keeps_its_watch_row_even_when_stopped() {
        let rows = vec![status("demo", "clock", None, "plugin", "stopped")];
        for all in [false, true] {
            let screen = watch_frame(&section(rows.clone(), all), false, all);
            assert!(
                screen
                    .lines()
                    .any(|line| line.contains("plugin clock") && line.contains("stopped")),
                "{screen}"
            );
        }
    }

    #[test]
    fn watch_folds_stopped_members_with_quiet_plugins() {
        let mut rows = fixture();
        let member = rows.iter_mut().find(|r| r.name == "lead-archive").unwrap();
        member
            .plugins
            .push(("clock: stopped".into(), tree::Tone::Faded));
        let folded = watch_frame(&section(rows.clone(), false), false, false);
        assert!(!folded.contains("lead-archive"), "{folded}");
        let expanded = watch_frame(&section(rows, true), false, true);
        assert!(
            expanded
                .lines()
                .any(|line| line.contains("lead-archive") && line.contains("[clock: stopped]")),
            "{expanded}"
        );
    }

    #[test]
    fn watch_keeps_a_stopped_delivery_member_visible_with_its_plugin_fault() {
        let mut rows = fixture();
        let member = rows.iter_mut().find(|r| r.name == "lead-archive").unwrap();
        member
            .plugins
            .push(("clock: exited".into(), tree::Tone::Alert));
        for all in [false, true] {
            let screen = watch_frame(&section(rows.clone(), all), false, all);
            assert!(
                screen
                    .lines()
                    .any(|line| line.contains("lead-archive") && line.contains("[clock: exited]")),
                "{screen}"
            );
        }
    }

    #[test]
    fn fold_keeps_marked_rows_and_their_path_through_a_stopped_team() {
        let marked = |kind, state| status("demo", "marked", Some("lead-root"), kind, state);
        let member = |state| marked("member", state);
        let delivery = serde_json::from_value(serde_json::json!({
            "outcome": "blocked", "reason": "input busy", "at": "2026-01-01T00:00:00Z",
            "id": "m1", "incarnation": "example"
        }))
        .unwrap();
        let mut expected_running = member("stopped");
        expected_running.expected_running = true;
        let mut undelivered = member("stopped");
        undelivered.delivery = Some(delivery);
        let mut unreadable_input = member("stopped");
        unreadable_input.input_unreadable = true;
        let cases = [
            (member("blocked"), '?'),
            (member("exited"), '✗'),
            (member("gate-inactive"), '!'),
            (expected_running, '!'),
            (undelivered, '!'),
            (unreadable_input, '!'),
            (member("stopping"), '◌'),
            (member("unknown"), '◌'),
            (marked("team", "unreadable"), '◌'),
        ];
        for (mut marked, mark) in cases {
            // Team rows identify themselves by their full paths.
            if marked.kind == "team" {
                marked.instance = "demo/marked".into();
                marked.parent = Some("demo/lead-root".into());
            }
            let nested = StatusRow {
                instance: if marked.kind == "team" {
                    "demo/archive/marked"
                } else {
                    "demo/archive"
                }
                .into(),
                parent: Some("demo/archive/lead-archive".into()),
                ..marked.clone()
            };
            let archive = "demo/archive";
            let rows = vec![
                row("demo", "lead-root", None),
                status("demo", "quiet-root", Some("lead-root"), "member", "stopped"),
                status(
                    archive,
                    "archive",
                    Some("demo/lead-root"),
                    "team",
                    "stopped",
                ),
                status(archive, "lead-archive", Some(archive), "member", "stopped"),
                status(
                    archive,
                    "quiet-child",
                    Some("lead-archive"),
                    "member",
                    "stopped",
                ),
                marked,
                nested,
            ];
            let screen = watch_frame(&section(rows, false), false, false);
            for branch in [format!("   ├─ {mark} "), format!("   │     ├─ {mark} ")] {
                assert!(
                    screen
                        .lines()
                        .any(|line| line.contains(&branch) && line.contains("marked")),
                    "{screen}"
                );
            }
            assert!(
                screen.contains("├─   archive") && screen.contains("└─   lead-archive"),
                "{screen}"
            );
            assert_eq!(screen.matches("└─ ▸ 1 stopped").count(), 2, "{screen}");
            assert!(!screen.contains("quiet-"), "{screen}");
        }
    }

    #[test]
    fn fold_watch_a_shows_all_and_folds_again_across_tab_switches() {
        let rows = fixture();
        let mut all = false;
        let mut messages = false;
        let press = |code, messages: &mut bool, all: &mut bool| {
            assert!(watch_key(
                messages,
                &mut None,
                &[],
                code,
                KeyModifiers::NONE,
                all
            ));
        };
        let folded = watch_frame(&section(rows.clone(), all), messages, all);
        assert!(folded.contains("Tab messages · a show all · q quit"));
        assert!(folded.contains("▸ 2 stopped"));
        press(KeyCode::Char('a'), &mut messages, &mut all);
        let current = section(rows.clone(), all);
        let expanded = watch_frame(&current, messages, all);
        assert!(expanded.contains("Tab messages · a fold · q quit"));
        for r in &rows {
            assert!(
                expanded.contains(&r.name),
                "missing {}:\n{expanded}",
                r.name
            );
        }
        assert!(!expanded.contains("▸ 2 stopped"));
        for _ in 0..2 {
            press(KeyCode::Tab, &mut messages, &mut all);
            if messages {
                press(KeyCode::Char('a'), &mut messages, &mut all);
                assert!(all, "a on the messages tab changed the fold state");
            }
            let screen = watch_frame(&current, messages, all);
            let footer = screen.lines().last().unwrap();
            assert_eq!(footer.contains("a fold"), !messages, "{footer}");
        }
        press(KeyCode::Char('a'), &mut messages, &mut all);
        assert_eq!(watch_frame(&section(rows, all), messages, all), folded);
    }

    #[test]
    fn fold_refresh_keeps_selection_when_a_live_sibling_joins_the_fold() {
        let mut rows = fixture();
        rows.push(row("demo", "spare-abcd", Some("lead-root")));
        let mut stopped = rows.clone();
        stopped.last_mut().unwrap().state = runtime::STOPPED.into();
        let label = "1 stopped team";
        let mut sections = vec![section(rows.clone(), false)];
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let frame = watch_frame(&sections[0], false, false);
        let before = frame.lines().position(|l| l.contains(label)).unwrap();
        // Rows start below the two-line band and the border.
        let mut selection = TableState::default().with_selected(Some(before - 3));
        replace_sections(
            vec![section(stopped.clone(), false)],
            false,
            &mut sections,
            &mut selection,
        );
        let screen = paint(&mut terminal, |frame| {
            draw(
                frame,
                "demo",
                &sections,
                false,
                &mut selection,
                "",
                None,
                true,
                None,
                Some(false),
                UNIX_EPOCH,
            );
        });
        let after = screen
            .lines()
            .position(|l| l.starts_with("│> ") && l.contains(label))
            .unwrap_or_else(|| panic!("{screen}"));
        assert_eq!(after + 1, before, "{screen}");
        let line = screen.lines().nth(after).unwrap();
        assert!(line.contains("▸ 1 stopped · 1 stopped team"), "{line}");
        let x = line.chars().position(|c| c == '▸').unwrap() + 2;
        let cell = &terminal.backend().buffer()[(x as u16, after as u16)];
        assert!(cell.modifier.contains(Modifier::REVERSED));
    }
}
