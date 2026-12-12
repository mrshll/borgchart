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
    map.fit(width, height);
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
    assert!(
        owls.iter()
            .all(|p| positions(&joined, "lead-owl").contains(p))
    );
    assert!(
        oaks.iter()
            .all(|p| positions(&joined, "crew-oak").contains(p))
    );
    assert_eq!(
        positions(&joined, "roads-west"),
        positions(&first, "roads-west")
    );
    assert_eq!(
        joined[(owls[2].0 as u16, owls[2].1 as u16 - 1)].symbol(),
        "·"
    );

    west = road("roads-west");
    west.rows[0].state = "stopped".into();
    west.rows.remove(1);
    map.sync(&[road("roads-north"), west]);
    let left = render(&mut map, 50, 18, false);
    assert_eq!(
        positions(&left, "roads-west"),
        positions(&first, "roads-west")
    );
    assert_eq!(left[(owls[2].0 as u16, owls[2].1 as u16 - 1)].symbol(), "·");
    assert!(!positions(&left, "crew-oak").contains(&oaks[1]));
    assert_eq!(positions(&left, "roads-north").len(), 1);
    for (width, height) in [(1, 1), (4, 2)] {
        let small = render(&mut map, width, height, false);
        assert!(small.content.iter().any(|cell| cell.symbol() == "+"));
    }
}

#[test]
fn map_plays_each_recent_route_once_through_its_shared_ancestor_and_settles() {
    let mut map = Map::default();
    let mut east = road("roads-east");
    let mut span = bridge();
    span.iter_mut()
        .find(|row| row.name == "crew-ash")
        .unwrap()
        .state = "blocked".into();
    east.rows.extend(span);
    map.sync(&[east, road("roads-west")]);
    let mut west = Snapshot::default();
    west.records
        .extend([record(1, 1, "roads-west/crew-oak", "roads-west/lead-owl")]);
    let mut east = Snapshot::default();
    map.observe("roads-east", &east, true);
    map.observe("roads-west", &west, true);
    map.fit(50, 18);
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
    let west_row = positions(&baseline, "roads-west")[0].1;
    assert!(marks(&baseline)[0].1 > west_row);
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
    map.fit(50, 18);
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
            cells.retain(|&(x, y)| x >= 28 && y < west_row);
        }
        // The ash-to-elm message turns at the nested lead. Neither the
        // parent of that lead nor the other tree's repeated IDs light up.
        assert!(
            !cells.is_empty() && cells.iter().all(|&(x, y)| x >= 28 && y < west_row),
            "{cells:?}"
        );
        let mark = marks(&pictured);
        assert_eq!(mark.len(), 1);
        let (x, y) = mark[0];
        assert_eq!(pictured[(x as u16, y as u16)].fg, rgb(expected));
        let (x, y) = positions(&pictured, "crew-elm")[0];
        assert_eq!(pictured[(x as u16 - 2, y as u16)].symbol(), "○");
        assert_eq!(pictured[(x as u16, y as u16)].fg, rgb(expected));
        let (x, y) = positions(&pictured, "crew-ash")[0];
        let alert = &pictured[(x as u16 - 2, y as u16)];
        assert_eq!(alert.symbol(), "?");
        assert_eq!(alert.fg, rgb(palette::ALERT));
        map.observe("roads-east", &east, true);
        map.observe("roads-west", &west, true);
    }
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
        assert!(positions(&pictured, marker)[0].1 > west_row);
    }
    assert_eq!(map.advance(zero + Duration::from_millis(5500)), None);
    let settled = render(&mut map, 50, 18, true);
    assert_eq!(marks(&settled), marks(&baseline));
    assert!(coloured_edges(&settled, rgb(palette::TEAM)).is_empty());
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
    map.fit(50, 18);
    assert_eq!(map.advance(Instant::now()), None);
    let plain = render(&mut map, 50, 18, false);
    let marker = positions(&plain, "◀");
    assert_eq!(marker.len(), 1);
    assert!(marker[0].1 < 9);
    assert!(plain.content.iter().all(|c| c.fg == Color::Reset));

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

#[test]
fn map_fits_three_small_trees_and_a_fifth_sibling_when_rows_are_available() {
    let mut map = Map::default();
    map.sync(&[road("roads-east"), road("roads-west"), road("roads-north")]);
    for width in [50, 58] {
        let shown = render(&mut map, width, 18, false);
        for tree in ["roads-east", "roads-west", "roads-north"] {
            assert_eq!(positions(&shown, tree).len(), 1, "{:?}", lines(&shown));
        }
    }
    let crowded = render(&mut map, 50, 4, false);
    assert!(lines(&crowded).iter().any(|line| line.contains("+")));
    assert!(!positions(&crowded, "roads-east").is_empty());
    assert!(positions(&crowded, "roads-north").is_empty());

    let mut east = road("roads-east");
    east.rows.extend(
        ["crew-ash", "crew-elm", "crew-fir", "crew-yew"]
            .map(|crew| row("roads-east", crew, Some("lead-owl"))),
    );
    map.sync(&[east]);
    let shown = render(&mut map, 50, 18, false);
    for crew in ["crew-oak", "crew-ash", "crew-elm", "crew-fir", "crew-yew"] {
        assert_eq!(positions(&shown, crew).len(), 1, "{:?}", lines(&shown));
    }
}

#[test]
fn map_keeps_the_visible_route_ahead_of_hidden_and_invalid_traffic() {
    let mut map = Map::default();
    map.sync(&[road("roads-east"), road("roads-west"), road("roads-north")]);
    let before = render(&mut map, 50, 4, true);
    assert!(positions(&before, "roads-north").is_empty());
    let mut east = Snapshot::default();
    let mut north = Snapshot::default();
    map.observe("roads-east", &east, true);
    map.observe("roads-north", &north, true);
    map.fit(50, 4);
    east.records
        .extend([record(1, 1, "external:survey", "roads-east/lead-owl")]);
    for seq in 2..10 {
        east.records.extend([record(
            seq,
            seq,
            "roads-east/lead-owl",
            "roads-west/crew-oak",
        )]);
        north
            .records
            .extend([record(seq, seq, "external:hidden", "roads-north/crew-oak")]);
    }
    map.observe("roads-east", &east, true);
    map.observe("roads-north", &north, true);
    map.fit(50, 4);
    let now = Instant::now();
    assert!(map.advance(now).is_some());
    let during = render(&mut map, 50, 4, true);
    assert_eq!(positions(&during, "▶").len(), 1, "{:?}", lines(&during));
    assert!(map.advance(now + Duration::from_millis(1500)).is_none());
    let settled = render(&mut map, 50, 4, true);
    assert_eq!(positions(&settled, "▶"), positions(&during, "▶"));
}

#[test]
fn map_recovers_after_status_failure_and_retires_the_route_after_deletion() {
    let mut map = Map::default();
    let mut initial = road("roads-east");
    let mut recovered = road("roads-east");
    initial
        .rows
        .insert(1, row("roads-east", "crew-ash", Some("lead-owl")));
    recovered
        .rows
        .push(row("roads-east", "crew-yew", Some("lead-owl")));
    map.sync(&[initial]);
    map.sync(&[road("roads-east")]);
    map.sync(&[section("roads-east", recovered.rows.clone())]);

    let mut snap = Snapshot::default();
    snap.records
        .extend([record(1, 1, "roads-east/crew-oak", "roads-east/lead-owl")]);
    map.observe("roads-east", &snap, true);
    let before = render(&mut map, 50, 18, true);
    assert_eq!(positions(&before, "◀").len(), 1);
    let id = recovered.inst.clone();
    map.sync(&[Section::from_status(
        id.clone(),
        Err("cannot read status".into()),
        false,
    )]);
    let unavailable = render(&mut map, 50, 18, true);
    assert!(positions(&unavailable, "crew-oak").is_empty());
    assert!(positions(&unavailable, "◀").is_empty());

    snap.records
        .extend([record(2, 2, "external:survey", "roads-east/crew-yew")]);
    map.observe("roads-east", &snap, true);
    map.sync(&[recovered]);
    map.observe("roads-east", &snap, true);
    map.fit(50, 18);
    assert!(map.advance(Instant::now()).is_none());
    let after = render(&mut map, 50, 18, true);
    assert_eq!(
        positions(&after, "crew-oak"),
        positions(&before, "crew-oak")
    );
    assert_eq!(positions(&after, "◀"), positions(&before, "◀"));

    map.sync(&[Section::from_status(id, Ok(Vec::new()), false)]);
    map.sync(&[road("roads-east")]);
    map.observe("roads-east", &snap, true);
    assert!(positions(&render(&mut map, 50, 18, true), "◀").is_empty());
}

#[test]
fn map_evicts_the_oldest_pending_route_after_all_trees_load() {
    let mut map = Map::default();
    let east = "roads-east";
    let west = "roads-west";
    map.sync(&[road(east), road(west)]);
    let mut early = Snapshot::default();
    let mut later = Snapshot::default();
    map.observe(east, &early, true);
    map.observe(west, &later, true);
    early
        .records
        .extend([record(1, 1, "external:anchor", "roads-east/lead-owl")]);
    map.observe(east, &early, true);
    map.fit(50, 18);
    let zero = Instant::now();
    assert!(map.advance(zero).is_some());

    for seq in 1..=8 {
        let to = if seq % 2 == 0 {
            "roads-west/lead-owl"
        } else {
            "roads-west/crew-oak"
        };
        let from = format!("external:west-{seq}");
        later.records.extend([record(seq, 19 + seq, &from, to)]);
    }
    map.observe(west, &later, true);
    map.fit(50, 18);

    // During the next refresh, the first tree publishes before the second
    // tree reports that four of the queued routes have lost an endpoint.
    let mut update = map.update();
    update.prepare([east, west].into_iter());
    update.sync_section(&road(east));
    for seq in 2..=6 {
        let from = format!("external:east-{seq}");
        early
            .records
            .extend([record(seq, 8 + seq, &from, "roads-east/lead-owl")]);
    }
    update.observe(east, &early, true);
    let mut west_now = road(west);
    west_now.rows.remove(1);
    update.sync_section(&west_now);
    update.observe(west, &later, true);
    map.apply(update);
    map.fit(50, 18);

    let labels = [
        "anchor", "east-3", "east-4", "east-5", "east-6", "west-2", "west-4", "west-6", "west-8",
    ];
    for (i, label) in labels.into_iter().enumerate() {
        assert!(
            map.advance(zero + Duration::from_millis(1500 * i as u64))
                .is_some()
        );
        let painted = render(&mut map, 50, 18, true);
        assert_eq!(
            positions(&painted, &format!("↗ {label}")).len(),
            1,
            "{:?}",
            lines(&painted)
        );
        let (x, y) = positions(&painted, "▶")[0];
        assert_eq!(painted[(x as u16, y as u16)].fg, rgb(palette::TEAM));
    }
    assert!(
        map.advance(zero + Duration::from_millis(1500 * 9))
            .is_none()
    );
    let settled = render(&mut map, 50, 18, true);
    assert_eq!(positions(&settled, "↗ west-8").len(), 1);
}

#[test]
fn map_keeps_a_drawable_fallback_through_pause_and_resize() {
    let mut map = Map::default();
    map.sync(&[road("roads-east")]);
    let mut snap = Snapshot::default();
    snap.records
        .extend([record(1, 1, "roads-east/lead-owl", "external:survey")]);
    map.observe("roads-east", &snap, true);
    let first = render(&mut map, 12, 18, true);
    let mark = positions(&first, "◀");
    assert_eq!(mark.len(), 1);
    let now = Instant::now();
    map.toggle(now);

    for seq in 2..=10 {
        snap.records
            .extend([record(seq, seq, "external:deep", "roads-east/crew-oak")]);
    }
    map.observe("roads-east", &snap, true);
    let paused = render(&mut map, 12, 18, true);
    assert_eq!(positions(&paused, "◀"), mark);
    map.toggle(now + Duration::from_secs(1));
    assert!(map.advance(now + Duration::from_secs(1)).is_none());
    assert_eq!(positions(&render(&mut map, 12, 18, true), "◀"), mark);

    let expanded = render(&mut map, 50, 18, true);
    assert_eq!(positions(&expanded, "↗ deep").len(), 1);
    assert_eq!(positions(&expanded, "▶").len(), 1);
    assert!(map.advance(now + Duration::from_secs(2)).is_none());

    snap.records
        .extend([record(11, 11, "external:deep", "roads-east/crew-oak")]);
    map.observe("roads-east", &snap, true);
    map.fit(50, 18);
    assert!(map.advance(now + Duration::from_secs(3)).is_some());
    map.toggle(now + Duration::from_secs(3));
    assert_eq!(positions(&render(&mut map, 12, 18, true), "◀"), mark);
    assert_eq!(
        positions(&render(&mut map, 50, 18, true), "↗ deep").len(),
        1
    );
    assert_eq!(positions(&render(&mut map, 12, 18, true), "◀"), mark);
    map.toggle(now + Duration::from_secs(3));
    assert!(map.advance(now + Duration::from_secs(3)).is_none());
    map.observe("roads-east", &snap, true);
    map.fit(50, 18);
    assert!(map.advance(now + Duration::from_secs(4)).is_none());
}

#[test]
fn map_reserves_overflow_space_below_deep_labels() {
    let crowded_east = || {
        let mut east = road("roads-east");
        east.rows.extend(bridge());
        for crew in ["crew-fir", "crew-yew", "crew-elm-two"] {
            east.rows
                .push(row("roads-east/span-fir", crew, Some("lead-owl")));
        }
        east
    };
    let mut map = Map::default();
    map.sync(&[crowded_east()]);
    let before = render(&mut map, 42, 12, false);
    assert_eq!(
        positions(&before, "crew-el…"),
        [(34, 10)],
        "{:?}",
        lines(&before)
    );
    map.sync(&[crowded_east(), road("roads-west"), road("roads-north")]);
    let shown = render(&mut map, 42, 12, false);
    assert_eq!(
        positions(&shown, "crew-el…"),
        positions(&before, "crew-el…")
    );
    assert!(positions(&shown, "roads-west").is_empty());
    assert!(
        lines(&shown).last().unwrap().contains("+6"),
        "{:?}",
        lines(&shown)
    );
}
