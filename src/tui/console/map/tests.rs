//! Rendered evidence for map placement, routing and playback.

use std::time::{Duration, Instant};

use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Color};

use crate::address::Instance;
use crate::bus::{SCHEMA, record::Record, store::Snapshot};
use crate::graph::layout::tests::row;
use crate::runtime::StatusRow;
use crate::state::StateDir;
use crate::tree::palette;
use crate::tui::rgb;

use super::{Map, Section};

pub(in crate::tui::console) fn section(id: &str, rows: Vec<StatusRow>) -> Section {
    Section::new(
        Instance {
            id: id.into(),
            state: StateDir::from_root(std::path::Path::new("/example/state").join(id).as_path()),
            record: serde_json::from_value(serde_json::json!({
                "schema": 1, "id": id, "template": "roads",
                "template_dir": "/example/roads", "folder": "/example/bridges",
                "created_at": "2026-01-01T00:00:00Z", "members": {}
            }))
            .unwrap(),
        },
        format!("{id}  folder /example/bridges"),
        rows,
        false,
    )
}

pub(in crate::tui::console) fn bridge() -> Vec<StatusRow> {
    let mut team = row(
        "roads-east/span-fir",
        "span-fir",
        Some("roads-east/lead-owl"),
    );
    team.kind = "team";
    team.running = Some(3);
    vec![
        team,
        row(
            "roads-east/span-fir",
            "lead-owl",
            Some("roads-east/span-fir"),
        ),
        row("roads-east/span-fir", "crew-ash", Some("lead-owl")),
        row("roads-east/span-fir", "crew-elm", Some("lead-owl")),
    ]
}

fn road(id: &str) -> Section {
    section(
        id,
        vec![
            row(id, "lead-owl", None),
            row(id, "crew-oak", Some("lead-owl")),
        ],
    )
}

fn record(seq: u64, at: u64, from: &str, to: &str) -> (u64, Record) {
    (
        seq,
        Record {
            ack_required: true,
            schema: SCHEMA,
            id: format!("m{seq}"),
            seq,
            at: format!("2026-01-01T12:00:{at:02}Z"),
            from: from.into(),
            to: to.into(),
            reply_to: Vec::new(),
            body: "Inspect the bridge deck".into(),
        },
    )
}

fn render(map: &mut Map, width: u16, height: u16, colour: bool) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| map.draw(frame, frame.area(), colour))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn lines(buffer: &Buffer) -> Vec<String> {
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|cells| cells.iter().map(|c| c.symbol()).collect())
        .collect()
}

fn positions(buffer: &Buffer, label: &str) -> Vec<(usize, usize)> {
    lines(buffer)
        .iter()
        .enumerate()
        .flat_map(|(y, line)| {
            line.chars()
                .collect::<Vec<_>>()
                .windows(label.chars().count())
                .enumerate()
                .filter_map(|(x, chars)| chars.iter().copied().eq(label.chars()).then_some((x, y)))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn map_keeps_existing_tree_and_member_positions_when_neighbors_join_stop_or_leave() {
    let mut east = road("roads-east");
    east.rows.extend(bridge());
    let mut west = road("roads-west");
    let mut map = Map::default();
    map.sync(&[east, west]);
    let first = render(&mut map, 50, 18, false);
    let owls = positions(&first, "lead-owl");
    let oaks = positions(&first, "crew-oak");
    assert_eq!(owls.len(), 3, "{:?}", lines(&first));
    assert_eq!(oaks.len(), 2, "{:?}", lines(&first));

    east = road("roads-east");
    east.rows.extend(bridge());
    east.rows
        .insert(1, row("roads-east", "crew-ash", Some("lead-owl")));
    west = road("roads-west");
    west.rows[0].state = "stopped".into();
    let north = road("roads-north");
    map.sync(&[north, east, west]);
    let joined = render(&mut map, 50, 18, false);
    assert_eq!(positions(&joined, "lead-owl"), owls);
    assert_eq!(positions(&joined, "crew-oak"), oaks);
    assert_eq!(
        positions(&joined, "roads-west"),
        positions(&first, "roads-west")
    );
    assert!(lines(&joined).iter().any(|line| line.contains("hidden")));
    assert_eq!(
        joined[(owls[2].0 as u16, owls[2].1 as u16 - 1)].symbol(),
        "·"
    );

    west = road("roads-west");
    west.rows.remove(1);
    map.sync(&[road("roads-north"), west]);
    let left = render(&mut map, 50, 18, false);
    assert_eq!(
        positions(&left, "roads-west"),
        positions(&first, "roads-west")
    );
    assert_eq!(positions(&left, "lead-owl").last(), Some(&owls[2]));
    assert!(positions(&left, "crew-oak").iter().all(|&(_, y)| y < 9));
    assert_eq!(positions(&left, "roads-north").len(), 1);
    for (width, height) in [(1, 1), (12, 4), (36, 8)] {
        let small = render(&mut map, width, height, false);
        assert!(
            lines(&small)
                .iter()
                .all(|line| line.chars().count() == usize::from(width))
        );
    }
    assert_eq!(
        positions(&render(&mut map, 50, 18, false), "lead-owl").last(),
        Some(&owls[2])
    );
}

#[test]
fn map_plays_each_recent_route_once_through_its_shared_ancestor_and_settles() {
    let mut map = Map::default();
    let mut east = road("roads-east");
    east.rows.extend(bridge());
    map.sync(&[east, road("roads-west")]);
    let mut west = Snapshot::default();
    west.records
        .extend([record(1, 1, "roads-west/crew-oak", "roads-west/lead-owl")]);
    let mut east = Snapshot::default();
    map.observe("roads-east", &east, true);
    map.observe("roads-west", &west, true);
    let zero = Instant::now();
    assert_eq!(map.advance(zero), None);
    let baseline = render(&mut map, 50, 18, true);
    let marks = |b: &Buffer| {
        positions(b, "◀")
            .into_iter()
            .chain(positions(b, "▶"))
            .collect::<Vec<_>>()
    };
    let coloured_edges = |b: &Buffer, colour: Color| {
        b.content
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                (c.fg == colour && "─╮╭╯╰│┤├┴┬┼".contains(c.symbol())).then_some((i % 50, i / 50))
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(marks(&baseline).len(), 1);
    assert!(marks(&baseline)[0].1 >= 9);
    assert!(coloured_edges(&baseline, rgb(palette::TEAM)).is_empty());

    // A partial store cannot establish a watermark beyond missing records.
    east.records.extend([record(
        1,
        2,
        "roads-east/span-fir/crew-ash",
        "roads-east/span-fir/crew-elm",
    )]);
    east.problems.push("a partial read".into());
    map.observe("roads-east", &east, true);
    assert_eq!(map.advance(zero), None);
    east.problems.clear();
    map.observe("roads-east", &east, true);
    west.records.extend([
        record(2, 3, "roads-west/lead-owl", "roads-west/crew-oak"),
        record(3, 4, "roads-west/crew-oak", "roads-west/lead-owl"),
    ]);
    map.observe("roads-west", &west, true);
    let mut colour_frames = Vec::new();
    for (ms, expected) in [
        (0, palette::TEAM),
        (500, palette::BUSY),
        (1000, palette::FADED),
    ] {
        assert_eq!(
            map.advance(zero + Duration::from_millis(ms)),
            Some(Duration::from_millis(500))
        );
        let pictured = render(&mut map, 50, 18, true);
        let mut cells = coloured_edges(&pictured, rgb(expected));
        if expected == palette::FADED {
            cells.retain(|&(x, y)| x >= 28 && y < 9);
        }
        // The ash-to-elm message turns at the nested lead. Neither the
        // parent of that lead nor the other tree's repeated IDs light up.
        assert!(
            !cells.is_empty() && cells.iter().all(|&(x, y)| x >= 28 && y < 9),
            "{cells:?}"
        );
        let mark = marks(&pictured);
        assert_eq!(mark.len(), 1);
        let (x, y) = mark[0];
        assert_eq!(pictured[(x as u16, y as u16)].fg, rgb(expected));
        colour_frames.push((ms, expected, cells));
        map.observe("roads-east", &east, true);
        map.observe("roads-west", &west, true);
    }
    println!("Highlighted route cells by phase {colour_frames:?}");
    let pause = zero + Duration::from_millis(1100);
    map.toggle(pause);
    let resume = pause + Duration::from_secs(1);
    assert_eq!(map.advance(resume), None);
    let paused = render(&mut map, 50, 18, true);
    let (x, y) = marks(&paused)[0];
    assert_eq!(paused[(x as u16, y as u16)].fg, rgb(palette::FADED));
    map.toggle(resume);
    for (ms, marker) in [(2500, "▶"), (4000, "◀")] {
        assert!(map.advance(zero + Duration::from_millis(ms)).is_some());
        let pictured = render(&mut map, 50, 18, true);
        assert_eq!(positions(&pictured, marker).len(), 1);
        assert!(positions(&pictured, marker)[0].1 >= 9);
    }
    assert_eq!(map.advance(zero + Duration::from_millis(5500)), None);
    let settled = render(&mut map, 50, 18, true);
    assert_eq!(marks(&settled), marks(&baseline));
    assert!(coloured_edges(&settled, rgb(palette::TEAM)).is_empty());
    println!("Settled marker at {:?}", marks(&settled));
}

#[test]
fn map_with_motion_off_ignores_foreign_endpoints_and_retires_deleted_routes() {
    let mut map = Map::default();
    map.sync(&[road("roads-east"), road("roads-west")]);
    let mut east = Snapshot::default();
    map.observe("roads-east", &east, false);
    east.records
        .extend([record(1, 1, "roads-east/crew-oak", "roads-east/lead-owl")]);
    map.observe("roads-east", &east, false);
    assert_eq!(map.advance(Instant::now()), None);
    let plain = render(&mut map, 50, 18, false);
    let marker = positions(&plain, "◀");
    assert_eq!(marker.len(), 1);
    assert!(marker[0].1 < 9);
    assert!(plain.content.iter().all(|c| c.fg == Color::Reset));
    println!("Unpainted marker at {:?}", marker);

    east.records
        .extend([record(2, 2, "roads-east/lead-owl", "roads-west/crew-oak")]);
    map.observe("roads-east", &east, false);
    assert_eq!(positions(&render(&mut map, 56, 18, false), "◀").len(), 1);
    assert_eq!(positions(&render(&mut map, 50, 18, false), "◀"), marker);

    let mut closed = road("roads-east");
    closed.rows.remove(1);
    map.sync(&[closed, road("roads-west")]);
    assert!(positions(&render(&mut map, 50, 18, false), "◀").is_empty());
    map.sync(&[road("roads-east"), road("roads-west")]);
    map.observe("roads-east", &east, false);
    assert!(positions(&render(&mut map, 50, 18, false), "◀").is_empty());
}
