//! Follow tree colours through the outside status screen in a private terminal.

use std::collections::BTreeSet;

use super::{Roads, Screen, Value};

#[derive(Clone, Copy, Debug, Default)]
struct Ink {
    indexed: Option<u8>,
    vivid: bool,
    reversed: bool,
}

struct PaintedLine {
    text: String,
    ink: Vec<Ink>,
}

fn painted_lines(screen: &Screen<'_>) -> Vec<PaintedLine> {
    // tmux emits SGR transitions between cells, retaining style across lines.
    let frame = screen.call(&["capture-pane", "-p", "-e", "-t", "screen:"]);
    let mut style = Ink::default();
    frame
        .lines()
        .map(|line| {
            let mut line = line;
            let mut text = String::new();
            let mut ink = Vec::new();
            while let Some((before, escape)) = line.split_once("\x1b[") {
                text.push_str(before);
                ink.extend(before.chars().map(|_| style));
                let (codes, rest) = escape.split_once('m').unwrap();
                let mut codes = codes.split(';').map(|code| code.parse::<u8>().unwrap_or(0));
                while let Some(code) = codes.next() {
                    match code {
                        0 => style = Ink::default(),
                        7 => style.reversed = true,
                        27 => style.reversed = false,
                        30..=37 | 90..=97 => {
                            style.indexed = None;
                            style.vivid = true;
                        }
                        38 => {
                            style.indexed = match codes.next() {
                                Some(5) => codes.next(),
                                Some(2) => {
                                    let _ = codes.nth(2);
                                    None
                                }
                                _ => panic!("unexpected foreground: {escape:?}"),
                            };
                            style.vivid = style
                                .indexed
                                .is_none_or(|i| !matches!(i, 240 | 245 | 250 | 252));
                        }
                        39 => {
                            style.indexed = None;
                            style.vivid = false;
                        }
                        48 => match codes.next() {
                            Some(5) => {
                                let _ = codes.next();
                            }
                            Some(2) => {
                                let _ = codes.nth(2);
                            }
                            _ => panic!("unexpected background: {escape:?}"),
                        },
                        _ => {}
                    }
                }
                line = rest;
            }
            text.push_str(line);
            ink.extend(line.chars().map(|_| style));
            PaintedLine { text, ink }
        })
        .collect()
}

impl PaintedLine {
    fn ink(&self, part: &str) -> &[Ink] {
        let (before, _) = self
            .text
            .split_once(part)
            .unwrap_or_else(|| panic!("missing {part:?} in {:?}", self.text));
        let start = before.chars().count();
        &self.ink[start..start + part.chars().count()]
    }

    fn colour(&self, part: &str, colour: u8) {
        let cells = self.ink(part);
        assert!(
            cells.iter().all(|ink| ink.indexed == Some(colour)),
            "expected {colour} on {part:?} in {:?}, got {cells:?}",
            self.text
        );
    }

    fn neutral(&self, part: &str) {
        let cells = self.ink(part);
        assert!(
            cells.iter().all(|ink| !ink.vivid),
            "expected neutral {part:?} in {:?}, got {cells:?}",
            self.text
        );
    }
}

fn row<'a>(frame: &'a [PaintedLine], contains: &str) -> &'a PaintedLine {
    frame
        .iter()
        .find(|row| row.text.contains(contains))
        .unwrap_or_else(|| panic!("missing {contains:?}"))
}

#[test]
fn outside_tree_colours_follow_roots_through_nested_teams_and_activity() {
    let roads = Roads::new();
    let env = &roads.env;
    env.write(
        "templates/bridges/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md, start: false}\n  pier: {template: oncall, parent: lead, start: false}\n",
    );
    env.write(
        "templates/oncall/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md, start: false}\n",
    );
    let west = roads.create("west");
    let east = roads.create("east-river-inspection");
    env.ok(&["create", &format!("{west}/span"), "--name", "fir"]);
    let span = format!("{west}/span-fir");
    env.ok(&["up", &span]);
    env.ok(&["create", &format!("{span}/lead"), "--name", "fir"]);
    env.ok(&["create", &format!("{span}/pier"), "--name", "oak"]);
    let pier = format!("{span}/pier-oak");
    env.ok(&["up", &pier]);
    env.ok(&["create", &format!("{pier}/lead"), "--name", "oak"]);
    env.write("home/fake-agent/codex-trust", "");
    env.ok(&["create", &format!("{west}/crew"), "--name", "ash"]);
    env.wait_for("crew at folder trust", || {
        env.state_of(&west, "crew") == "blocked"
    });

    let east_lead = format!("{east}/lead-owl");
    let inspect = roads.send(&west, "lead-owl", &east_lead, "Inspect the bridge", &[]);
    let check = roads.send(
        &span,
        "lead-fir",
        &format!("{west}/lead-owl"),
        "Check the pier",
        &[],
    );
    let open = roads.send(&east, "lead-owl", "external:owner", "Open the pier?", &[]);
    for (root, id, at) in [
        (&east, inspect, "2026-01-01T12:34:01Z"),
        (&west, check, "2026-01-01T12:34:02Z"),
        (&east, open, "2026-01-01T12:34:03Z"),
    ] {
        roads.set_message_time(root, &id, at);
    }
    env.tmux(&[
        "send-keys",
        "-t",
        &format!("brg-{west}:lead-owl"),
        "work 120",
        "Enter",
    ]);
    env.wait_for("west lead working", || {
        env.state_of(&west, "lead") == "working"
    });
    env.tmux(&[
        "send-keys",
        "-t",
        &format!("brg-{span}:lead-fir"),
        "unreadable",
        "Enter",
    ]);

    for (width, height) in [("60", "24"), ("120", "36")] {
        for plain in [false, true] {
            let mut command = env.cmd(&["status", "-i"]);
            command.env("NO_COLOR", if plain { "1" } else { "" });
            let screen = Screen::open(env, &command, width, height);
            screen.wait_for(
                "both trees, working and blocked rows, an idle alert and all traffic",
                |text| {
                    text.contains(&format!("{west}  folder "))
                        && text.contains(&format!("{east}  folder "))
                        && text.contains("● 1 working")
                        && text.contains("◆ span-fir")
                        && text.contains("◆ pier")
                        && text.contains("? crew-ash")
                        && text
                            .lines()
                            .any(|line| line.contains("! lead-fi") && line.contains(" idle "))
                        && text
                            .lines()
                            .any(|line| line.contains("lead-owl") && line.contains(" working "))
                        && text.contains("Inspect the")
                        && text.contains("Check the")
                        && text.contains("Open the")
                        && text.contains("q quit")
                },
            );
            let frame = painted_lines(&screen);
            let alert = row(&frame, "! lead-fi");
            alert.neutral("idle");
            if !plain {
                let mark = alert.ink("!")[0];
                assert!(mark.vivid && !mark.reversed, "{}", alert.text);
                assert!(
                    alert.ink("idle").iter().all(|ink| ink.reversed),
                    "{}",
                    alert.text
                );
            }
            let summary = row(&frame, "● 1 working");
            summary.neutral("● 1 working");
            if !plain {
                assert!(summary.ink("!")[0].vivid, "{}", summary.text);
            }
            let east_header = row(&frame, &format!("{east}  folder "));
            let west_header = row(&frame, &format!("{west}  folder "));
            let child = row(&frame, "◆ span-fir");
            let grandchild = row(&frame, "◆ pier");
            let blocked = row(&frame, "? crew-ash");
            let working = frame
                .iter()
                .find(|line| line.text.contains("lead-owl") && line.text.contains(" working "))
                .unwrap();
            let route = row(&frame, "Inspect the");
            let relative = row(&frame, "Check the");
            let owner = row(&frame, "Open the");
            let (_, recipient) = route.text.split_once(" -> ").unwrap();
            let (qualified_root, member) = recipient.split_once('/').unwrap();
            assert_eq!(qualified_root == east, width == "120", "{}", route.text);
            let relative_endpoint = if width == "60" {
                "span-fir/le…fir"
            } else {
                "span-fir/lead-fir"
            };
            relative.neutral(&format!("{relative_endpoint} -> lead-owl  Check the"));
            for (line, part) in [
                (east_header, "  folder "),
                (child, " span-fir"),
                (child, "1 running"),
                (grandchild, " pier"),
                (blocked, " crew-ash"),
                (blocked, " (folder trust)"),
                (working, "lead-owl"),
                (working, " working "),
                (route, "lead-owl -> "),
                (owner, " -> @owner  Open the"),
            ] {
                line.neutral(part);
            }
            route.neutral(&format!("/{member}"));
            assert!(east_header.ink(&east).iter().all(|ink| ink.reversed));
            let mark = working
                .text
                .split_once(" lead-owl")
                .unwrap()
                .0
                .chars()
                .last()
                .unwrap();
            if plain {
                assert_eq!(mark, '●');
                for line in &frame {
                    assert!(
                        line.ink
                            .iter()
                            .all(|ink| ink.indexed.is_none() && !ink.vivid),
                        "{}",
                        line.text
                    );
                }
            } else {
                assert!(('⠁'..='⣿').contains(&mark), "{}", working.text);
                east_header.colour(&east, 39);
                west_header.colour(&west, 214);
                child.colour("◆", 214);
                grandchild.colour("◆", 214);
                blocked.colour("?", 204);
                blocked.colour("blocked", 204);
                route.colour(&west, 214);
                route.colour(qualified_root, 39);
                if width == "120" {
                    working.neutral("§ opus high");
                    blocked.neutral("Λ example-model");
                    screen.keys(&["Enter"]);
                    screen.wait(&format!("{east} is a team"));
                    let feedback = painted_lines(&screen);
                    let feedback = row(&feedback, " is a team");
                    feedback.colour(&east, 39);
                    feedback.neutral(" is a team");
                }
            }
            screen.close();
        }
    }

    let screen = Screen::open(
        env,
        env.cmd(&["status", &span, "-i"]).env("NO_COLOR", ""),
        "120",
        "36",
    );
    screen.wait_for("the named child and cross-tree Activity", |text| {
        text.contains(&format!("{span}  folder "))
            && text.contains("◆ pier")
            && text.contains("Inspect the bridge")
    });
    let frame = painted_lines(&screen);
    let header = row(&frame, &format!("{span}  folder "));
    header.colour(&west, 214);
    header.neutral("/span-fir  folder ");
    row(&frame, "◆ pier").colour("◆", 214);
    row(&frame, "Inspect the bridge").colour(&east, 39);
    screen.close();
}

#[test]
fn outside_tree_colours_rank_bare_json_roots_even_when_the_view_is_scoped() {
    let roads = Roads::new();
    let env = &roads.env;
    let west = roads.create("west");
    for name in [
        "cedar", "elm", "birch", "hemlock", "ash", "dogwood", "fir", "ginkgo",
    ] {
        env.ok(&[
            "create",
            "roads",
            env.path("work/a").to_str().unwrap(),
            "--name",
            name,
        ]);
    }
    let cedar = "roads-cedar";
    let historical = roads.create("alder");
    roads.send(
        &west,
        "lead-owl",
        "external:owner",
        "Current inspection",
        &[],
    );
    roads.send(
        &historical,
        "lead-owl",
        &format!("{west}/lead-owl"),
        "Previous inspection",
        &[],
    );
    env.ok(&["stop", &historical]);
    env.ok(&["delete", &historical]);

    let out = env.ok(&["status", "--json"]);
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let roots: BTreeSet<_> = rows
        .iter()
        .map(|row| row["team"].as_str().unwrap().split('/').next().unwrap())
        .collect();
    assert_eq!(roots.len(), 9);
    assert!(rows.len() > roots.len());
    assert!(!roots.contains(historical.as_str()));

    let screen = Screen::open(
        env,
        env.cmd(&["status", cedar, "-i"]).env("NO_COLOR", ""),
        "120",
        "36",
    );
    screen.wait_for(
        "a scoped quiet tree, ninth root and historical sender",
        |text| {
            text.contains(&format!("{cedar}  folder "))
                && text.contains("Current inspection")
                && text.contains("Previous inspection")
        },
    );
    let frame = painted_lines(&screen);
    row(&frame, &format!("{cedar}  folder ")).colour(cedar, 204);
    row(&frame, "Current inspection").colour(&west, 39);
    let historical_route = row(&frame, "Previous inspection");
    historical_route.colour(&historical, 39);
    historical_route.colour(&west, 39);
    screen.close();
}
