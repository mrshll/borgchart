//! Render and drive the console with controlled snapshots.

use ratatui::{Terminal, backend::TestBackend};

use super::*;
use crate::bus::{SCHEMA, record::Record};
use crate::tui::reviews::tests::{
    complete_read, disconnect_read, hold_empty_read, hold_read, queued, review,
};

fn render(console: &mut Console, (width, height): (u16, u16), notice: &str) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            console.draw(frame, &[], false, notice, false, |_, _, _| None);
        })
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(width))
        .map(|cells| cells.iter().map(|c| c.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn message(tree: &str, seq: u64, second: u64, body: &str) -> Need {
    Need::Message(
        Message {
            tree: tree.into(),
            record: Record {
                ack_required: true,
                schema: SCHEMA,
                id: format!("m{seq}"),
                seq,
                at: format!("2026-01-01T12:00:{second:02}Z"),
                from: format!("{tree}/lead-owl"),
                to: "external:owner".into(),
                reply_to: Vec::new(),
                body: body.into(),
            },
        },
        None,
    )
}

fn apply_messages(console: &mut Console, items: impl IntoIterator<Item = Need>) {
    let mut snapshot = local::Local::default();
    snapshot.needs.items.extend(items);
    snapshot.needs.sort_local();
    console.apply(snapshot);
}

fn selected_row(frame: &str) -> &str {
    frame.lines().find(|line| line.starts_with('>')).unwrap()
}

#[test]
fn enter_and_space_leave_the_selected_need_unchanged() {
    for key in [KeyCode::Enter, KeyCode::Char(' ')] {
        let mut console = Console::default();
        let mut notice = String::new();
        let size = (60, 24);
        apply_messages(
            &mut console,
            [message("roads-east", 1, 20, "Inspect the bridge")],
        );
        console.key(KeyCode::Tab.into(), &mut notice, || {});
        let before = render(&mut console, size, &notice);
        assert!(
            selected_row(&before).contains("Inspect the bridge"),
            "{before}"
        );

        let input = console.key(key.into(), &mut notice, || {
            panic!("{key:?} attempted a write in Needs you")
        });
        assert!(
            matches!(input, Input::Handled),
            "{key:?} requested an action"
        );
        assert_eq!(render(&mut console, size, &notice), before, "{key:?}");
    }
}

#[test]
fn refresh_removals_follow_surviving_neighbours_when_a_tree_moves() {
    let mut console = Console::default();
    let newest = message("roads-east", 1, 50, "Approve the east ramp");
    let second = message("roads-east", 2, 40, "Check the east deck");
    let oldest = message("roads-east", 3, 10, "Inspect the east pier");
    let west = message("roads-west", 4, 30, "Survey the west pier");
    let north = message("roads-north", 5, 20, "Visit the north pier");
    let size = (60, 30);
    apply_messages(
        &mut console,
        [newest, second, oldest.clone(), west.clone(), north.clone()],
    );
    console.key(KeyCode::Tab.into(), &mut String::new(), || {});
    let initial = render(&mut console, size, "");
    assert!(
        selected_row(&initial).contains("Approve the east ramp"),
        "{initial}"
    );

    apply_messages(&mut console, [oldest, west.clone(), north]);
    let moved = render(&mut console, size, "");
    assert!(moved.find("roads-west · 1").unwrap() < moved.find("roads-east · 1").unwrap());
    assert!(
        selected_row(&moved).contains("Inspect the east pier"),
        "{moved}"
    );

    apply_messages(
        &mut console,
        [west, message("roads-south", 6, 15, "Open the south ramp")],
    );
    let earlier = render(&mut console, size, "");
    assert!(
        selected_row(&earlier).contains("Survey the west pier"),
        "{earlier}"
    );

    console.key(KeyCode::Char('G').into(), &mut String::new(), || {});
    apply_messages(
        &mut console,
        [message("roads-east", 7, 57, "Reopen the east ramp")],
    );
    let replaced = render(&mut console, size, "");
    assert!(
        selected_row(&replaced).contains("Reopen the east ramp"),
        "{replaced}"
    );
}

#[test]
fn flattened_need_labels_share_the_text_column_without_stripping_other_indentation() {
    let mut console = Console::default();
    let samples = [
        ("NEED:\nInspect the pier", "Inspect the pier"),
        ("NEED:\tSurvey the deck", "Survey the deck"),
        ("NEED: \u{2028}\u{2029}  Open the ramp", "Open the ramp"),
        ("  Visit the span", "  Visit the span"),
        ("need:  Check the gate", "need:  Check the gate"),
        ("Review:  Repair the gate", "Review:  Repair the gate"),
        ("NE\u{7f}ED: Check the bolts", "NEED: Check the bolts"),
    ];
    apply_messages(
        &mut console,
        samples
            .iter()
            .enumerate()
            .map(|(i, (body, _))| message("roads-east", i as u64 + 1, 59 - i as u64, body)),
    );
    console.key(KeyCode::Tab.into(), &mut String::new(), || {});
    let frame = render(&mut console, (60, 40), "");
    let actual: Vec<_> = frame
        .lines()
        .skip_while(|row| !row.starts_with('>'))
        .step_by(2)
        .take(samples.len())
        .map(|row| row[7..].trim_end())
        .collect();
    assert_eq!(actual, samples.map(|(_, expected)| expected));
}

#[test]
fn paging_through_repeated_headings_keeps_selection_visible_and_pages_reachable() {
    const COUNT: usize = 9;
    let number =
        |row: &str| -> Option<usize> { row.split_once("Survey marker ")?.1.get(..2)?.parse().ok() };
    for height in [10, 20, 21, 24] {
        let mut console = Console::default();
        apply_messages(
            &mut console,
            (0..COUNT).map(|i| {
                let tree = if i < 6 { "roads-east" } else { "roads-west" };
                message(
                    tree,
                    i as u64 + 1,
                    59 - i as u64,
                    &format!("Survey marker {i:02}"),
                )
            }),
        );
        let mut notice = String::new();
        console.key(KeyCode::Tab.into(), &mut notice, || {});
        let mut frame = render(&mut console, (60, height), "");
        for (key, start, end) in [
            (KeyCode::PageDown, 0, COUNT - 1),
            (KeyCode::PageUp, COUNT - 1, 0),
        ] {
            let mut selected = number(selected_row(&frame)).unwrap();
            assert_eq!(selected, start, "{frame}");
            let list = |frame: &str| {
                frame
                    .lines()
                    .skip(1)
                    .take_while(|row| !row.starts_with('─'))
                    .filter_map(number)
                    .collect::<Vec<_>>()
            };
            let mut visible = list(&frame);
            for _ in 0..COUNT {
                if selected == end {
                    break;
                }
                console.key(key.into(), &mut notice, || {});
                let next = render(&mut console, (60, height), "");
                let target = number(selected_row(&next)).unwrap();
                let next_visible = list(&next);
                assert!(
                    target.abs_diff(end) < selected.abs_diff(end),
                    "{frame}\n{next}"
                );
                if height == 10 {
                    assert_eq!(next_visible, [target], "{next}");
                    assert_eq!(target.abs_diff(selected), 1, "{frame}\n{next}");
                } else {
                    assert!(
                        next_visible.iter().any(|i| visible.contains(i))
                            || (height == 20
                                && selected.abs_diff(target) == 1
                                && selected.min(target) == 5),
                        "{frame}\n{next}"
                    );
                    let heading = if target < 6 {
                        "roads-east · 6"
                    } else {
                        "roads-west · 3"
                    };
                    assert!(next.contains(heading), "{next}");
                }
                selected = target;
                visible = next_visible;
                frame = next;
            }
            assert_eq!(selected, end, "{frame}");
        }
    }
}

fn publish(console: &mut Console, items: Vec<Review>, limited: bool) {
    complete_read(&mut console.reviews, items, limited);
    console.refresh_reviews();
}

fn show_confirmation(console: &mut Console, review: &Review) {
    console.confirmation = Some(Confirmation {
        review: Box::new(review.clone()),
        method: ReviewMergeMethod::default(),
        drawn_at: None,
        stale: false,
    });
}

fn first_detail_line<'a>(frame: &'a str, title: &str) -> &'a str {
    frame
        .lines()
        .skip_while(|line| !line.starts_with(title))
        .nth(1)
        .unwrap()
        .trim_end()
}

#[test]
fn tied_requests_pair_once_and_refreshes_keep_the_selected_tree_and_message() {
    let size = (60, 36);
    let mut console = Console::default();
    let mut notice = String::new();
    let bridge = review("roads/bridges", "Repair west pier");
    let url = bridge.target.url();
    let west = message("roads-west", 1, 20, &format!("West drawing {url}"));
    let east = message("roads-east", 1, 20, &format!("East drawing {url}"));
    let second_east = message("roads-east", 2, 20, &format!("Second east drawing {url}"));
    let newer = message(
        "roads-west",
        2,
        30,
        "Count deck bolts https://git.example.test/roads/bridges/pull/42",
    );
    let original = [west.clone(), east, second_east, newer.clone()];
    apply_messages(&mut console, original.clone());
    publish(&mut console, vec![bridge.clone()], true);
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    render(&mut console, size, "");
    console.key(KeyCode::Down.into(), &mut notice, || {});
    let frame = render(&mut console, size, "");
    assert!(selected_row(&frame).contains("West drawing"), "{frame}");
    assert!(
        frame.contains("[Needs you 4]") && frame.contains("Second east drawing"),
        "{frame}"
    );
    assert!(!frame.contains("East drawing"), "{frame}");
    assert_eq!(
        frame
            .lines()
            .filter(|row| row.contains("\u{f407} roads/bridges #42"))
            .count(),
        1,
        "{frame}"
    );

    // The readable part of an incomplete local snapshot can still pair, and
    // m1 in this tree keeps its selection even though the other tree used m1 too.
    let mut snapshot = local::Local::default();
    snapshot.needs.items.extend([west.clone(), newer]);
    snapshot.needs.unavailable.push("roads-east".into());
    snapshot.needs.sort_local();
    console.apply(snapshot);
    let partial = render(&mut console, size, "");
    assert!(selected_row(&partial).contains("\u{f407}"), "{partial}");
    assert!(
        partial.contains("roads-west m1") && partial.contains("inbox unavailable: roads-east"),
        "{partial}"
    );
    assert!(partial.contains("reviews may be missing"), "{partial}");

    disconnect_read(&mut console.reviews);
    assert!(console.refresh_reviews());
    let failed = render(&mut console, size, "");
    assert!(selected_row(&failed).contains("West drawing"), "{failed}");
    assert!(
        !failed.contains("m merge") && failed.contains("Retrying"),
        "{failed}"
    );

    publish(&mut console, vec![bridge], false);
    apply_messages(&mut console, original);
    let recovered = render(&mut console, size, "");
    assert!(
        selected_row(&recovered).contains("West drawing"),
        "{recovered}"
    );
    assert!(
        recovered.contains("[Needs you 4]") && !recovered.contains("partial"),
        "{recovered}"
    );
}

#[test]
fn a_vanished_paired_message_selects_its_neighbour_with_unscrolled_detail() {
    let size = (60, 24);
    let mut console = Console::default();
    let mut notice = String::new();
    let bridge = review("roads/bridges", "Repair west pier");
    let url = bridge.target.url();
    let body = format!("East drawing {url}\n\n{}", "Measure the deck.\n".repeat(12));
    let east = message("roads-east", 1, 30, &body);
    let north = message("roads-north", 1, 25, "Survey the north gate");
    let west = message("roads-west", 1, 20, &format!("West drawing {url}"));
    apply_messages(&mut console, [north.clone()]);
    publish(&mut console, vec![bridge], false);
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    render(&mut console, size, "");
    console.key(KeyCode::Char('G').into(), &mut notice, || {});
    let standalone = render(&mut console, size, "");
    assert!(
        selected_row(&standalone).contains("\u{f407} roads/bridges #42"),
        "{standalone}"
    );

    apply_messages(&mut console, [east, north.clone(), west.clone()]);
    let paired = render(&mut console, size, "");
    assert!(
        selected_row(&paired).contains("\u{f407} roads/bridges #42")
            && paired.contains("roads-east m1"),
        "{paired}"
    );
    console.key(KeyCode::Char('J').into(), &mut notice, || {});
    let scrolled = render(&mut console, size, "");
    assert_eq!(
        first_detail_line(&scrolled, "── Pull request"),
        "Repair west pier",
        "{scrolled}"
    );

    apply_messages(&mut console, [north, west]);
    let refreshed = render(&mut console, size, "");
    assert!(
        selected_row(&refreshed).contains("Survey the north gate"),
        "{refreshed}"
    );
    assert!(
        first_detail_line(&refreshed, "── Message").starts_with("roads-north m1"),
        "{refreshed}"
    );
    console.key(KeyCode::Down.into(), &mut notice, || {});
    let west = render(&mut console, size, "");
    assert!(
        selected_row(&west).contains("\u{f407} roads/bridges #42")
            && west.contains("roads-west m1"),
        "{west}"
    );
}

#[test]
fn a_narrow_review_row_keeps_the_number_before_the_glyph() {
    let mut console = Console::default();
    let mut bridge = review("roads/bridges", "Repair west pier");
    bridge.target.number = 12345;
    let url = bridge.target.url();
    publish(&mut console, vec![bridge], false);
    console.key(KeyCode::Tab.into(), &mut String::new(), || {});

    // The same number remains visible after a message takes the review's slot.
    for paired in [false, true] {
        if paired {
            apply_messages(&mut console, [message("roads-east", 1, 30, &url)]);
        }
        for (width, expected) in [
            (13, "#123…"),
            (14, "#12345"),
            (15, "#12345"),
            (16, "\u{f407} #12345"),
        ] {
            let frame = render(&mut console, (width, 24), "");
            assert!(
                selected_row(&frame).trim_end().ends_with(expected),
                "{frame}"
            );
        }
    }
}

#[test]
fn a_paired_reply_keeps_its_original_and_draft_when_the_review_disappears() {
    let size = (60, 24);
    let mut console = Console::default();
    let mut notice = String::new();
    let bridge = review("roads/bridges", "Repair west pier");
    let panels = (0..20)
        .map(|i| format!("Deck panel {i:02}\n"))
        .collect::<String>();
    let body = format!("Inspect the drawings\n{}\n{panels}", bridge.target.url());
    let east = message("roads-east", 1, 20, &body);
    let west = message("roads-west", 1, 30, "Check the footing");
    apply_messages(&mut console, [east.clone()]);
    publish(&mut console, vec![bridge.clone()], false);
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    let paired = render(&mut console, size, "");
    assert!(selected_row(&paired).contains("\u{f407}"), "{paired}");
    console.key(KeyCode::Char('R').into(), &mut notice, || {});
    console.paste("Proceed with the drawings", &mut notice);
    render(&mut console, size, "");
    console.key(KeyCode::PageDown.into(), &mut notice, || {});
    let draft = render(&mut console, size, "");
    assert!(
        draft.contains("Deck panel 09") && !draft.contains("Deck panel 00"),
        "{draft}"
    );

    publish(&mut console, vec![], false);
    apply_messages(&mut console, [west.clone()]);
    apply_messages(&mut console, [west, east]);
    let still_editing = render(&mut console, size, "");
    assert!(
        still_editing.contains("Reply to m1 · To roads-east/lead-owl"),
        "{still_editing}"
    );
    assert!(
        still_editing.contains("Deck panel 09") && !still_editing.contains("Deck panel 00"),
        "{still_editing}"
    );
    assert!(
        still_editing.contains("Proceed with the drawings▏"),
        "{still_editing}"
    );
    console.key(KeyCode::Esc.into(), &mut notice, || {});
    let original = render(&mut console, size, "");
    assert!(
        selected_row(&original).contains("Inspect the drawings"),
        "{original}"
    );
    assert!(
        original.contains("roads-east m1") && !original.contains("m merge"),
        "{original}"
    );
}

#[test]
fn a_paired_confirmation_cannot_switch_to_a_new_head_or_a_merge_queue() {
    let size = (60, 24);
    let mut console = Console::default();
    let mut notice = String::new();
    let original = review("roads/bridges", "Repair west pier");
    let message = message("roads-east", 1, 20, &original.target.url());
    apply_messages(&mut console, [message]);
    publish(&mut console, vec![original.clone()], false);
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    let pair = render(&mut console, size, "");
    assert!(
        pair.lines()
            .last()
            .unwrap()
            .contains("R reply  o open  y copy  m merge"),
        "{pair}"
    );
    console.key(KeyCode::Char('m').into(), &mut notice, || {});
    let confirming = render(&mut console, size, "");
    assert!(
        confirming.contains(&original.head) && confirming.contains("y merge"),
        "{confirming}"
    );

    let mut changed = original.clone();
    changed.head = "99cd413a699767f1e37719fea9150e31788b8afe".into();
    publish(&mut console, vec![queued(changed)], false);
    console.confirm(
        KeyCode::Char('y').into(),
        &mut notice,
        || Some(size),
        |_, _, _| panic!("queued key attempted a merge after the paired review changed"),
    );
    let stale = render(&mut console, size, "");
    assert!(
        stale.contains("PR changed") && !stale.contains("y merge"),
        "{stale}"
    );
    console.key(KeyCode::Char('n').into(), &mut notice, || {});
    let queued = render(&mut console, size, "");
    assert!(
        queued
            .lines()
            .last()
            .unwrap()
            .contains("R reply  o open  y copy"),
        "{queued}"
    );
    assert!(!queued.contains("m merge"), "{queued}");
    console.key(KeyCode::Char('m').into(), &mut notice, || {});
    let refusal = render(&mut console, size, &notice);
    assert!(
        refusal.contains("Use GitHub for this PR's merge queue"),
        "{refusal}"
    );

    let hidden = render(&mut console, (11, 24), "");
    assert!(!hidden.contains("e done"), "{hidden}");
    for key in ['e', 'R'] {
        notice.clear();
        console.key(KeyCode::Char(key).into(), &mut notice, || {
            panic!("hidden message acknowledged")
        });
        assert!(notice.is_empty(), "{key}: {notice}");
        assert_eq!(render(&mut console, (11, 24), ""), hidden, "{key}");
    }
}

#[test]
fn detail_scroll_survives_a_local_reorder_and_resets_for_a_replacement_at_the_same_index() {
    let size = (60, 24);
    let body = (0..20)
        .map(|i| format!("Deck line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut console = Console::default();
    let mut notice = String::new();
    let original = message("roads-east", 1, 20, &body);
    apply_messages(&mut console, [original.clone()]);
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    let top = render(&mut console, size, "");
    assert_eq!(
        first_detail_line(&top, "── Message"),
        "roads-east m1 · 2026-01-01T12:00:20Z"
    );
    for (key, modifiers, expected) in [
        (
            'J',
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            "roads-east m1 · 2026-01-01T12:00:20Z",
        ),
        ('J', KeyModifiers::SHIFT, "From roads-east/lead-owl"),
        ('J', KeyModifiers::NONE, ""),
        ('K', KeyModifiers::SHIFT, "From roads-east/lead-owl"),
    ] {
        console.key(
            KeyEvent::new(KeyCode::Char(key), modifiers),
            &mut notice,
            || {},
        );
        let frame = render(&mut console, size, "");
        assert_eq!(first_detail_line(&frame, "── Message"), expected, "{frame}");
    }

    let west = message("roads-west", 1, 25, "Open the west gate");
    apply_messages(&mut console, [west, original]);
    let reordered = render(&mut console, size, "");
    assert!(
        selected_row(&reordered).contains("Deck line 0"),
        "{reordered}"
    );
    assert_eq!(
        first_detail_line(&reordered, "── Message"),
        "From roads-east/lead-owl"
    );

    apply_messages(
        &mut console,
        [
            message("roads-west", 2, 25, "Close the west gate"),
            message("roads-east", 2, 20, &body),
        ],
    );
    let replacement = render(&mut console, size, "");
    assert_eq!(
        first_detail_line(&replacement, "── Message"),
        "roads-east m2 · 2026-01-01T12:00:20Z",
        "{replacement}"
    );
}

#[test]
fn reply_keeps_the_captured_body_and_recovers_the_original_selection_after_a_partial_read() {
    let mut console = Console::default();
    let mut notice = String::new();
    let size = (60, 24);
    let original = message(
        "roads-east",
        1,
        20,
        &format!("Inspect the deck\n{}", "Check each panel\n".repeat(20)),
    );
    let newer = message("roads-west", 1, 25, "Survey the ramp");
    apply_messages(&mut console, [original.clone()]);
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    render(&mut console, size, "");
    console.key(KeyCode::Char('J').into(), &mut notice, || {});
    console.key(KeyCode::Char('R').into(), &mut notice, || {});
    console.paste("Check the deck first", &mut notice);

    apply_messages(&mut console, [newer.clone()]);
    let missing = render(&mut console, size, "");
    assert!(
        missing
            .lines()
            .any(|line| line.starts_with("Inspect the deck"))
            && missing.contains("Check the deck first▏"),
        "{missing}"
    );
    assert!(!missing.contains("Survey the ramp"), "{missing}");
    apply_messages(&mut console, [newer, original]);
    console.key(KeyCode::Esc.into(), &mut notice, || {});
    let restored = render(&mut console, size, "");
    assert!(
        selected_row(&restored).contains("Inspect the deck"),
        "{restored}"
    );
    assert_eq!(
        first_detail_line(&restored, "── Message"),
        "From roads-east/lead-owl"
    );
}

#[test]
fn reply_rule_keeps_the_message_id_and_member_of_a_long_nested_recipient() {
    let mut console = Console::default();
    let mut notice = String::new();
    let tree = "roads-east/bridge-inspection-north/west-ramp";
    apply_messages(&mut console, [message(tree, 1047, 20, "Inspect the deck")]);
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    render(&mut console, (60, 24), "");
    console.key(KeyCode::Char('R').into(), &mut notice, || {});
    console.paste("Check the deck first", &mut notice);

    for size in [(60, 24), (120, 36), (200, 60)] {
        let frame = render(&mut console, size, "");
        let rule = frame.lines().nth_back(1).unwrap();
        let reply = rule.rsplit('┴').next().unwrap();
        let recipient = reply
            .strip_prefix("── Reply to m1047 · To ")
            .unwrap_or_else(|| panic!("{size:?}\n{frame}"))
            .split_whitespace()
            .next()
            .unwrap();
        if size.0 == 200 {
            assert_eq!(recipient, format!("{tree}/lead-owl"), "{frame}");
        } else {
            assert!(
                recipient.starts_with("roads-east")
                    && recipient.contains('…')
                    && recipient.ends_with("/lead-owl"),
                "{size:?}\n{frame}"
            );
        }
    }
}

#[test]
fn reply_paging_advances_with_one_body_row_and_clamps_after_a_warning_and_resize() {
    let mut console = Console::default();
    let mut notice = String::new();
    let body = (0..12)
        .map(|i| format!("Panel {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    apply_messages(&mut console, [message("roads-east", 1, 20, &body)]);
    let start = (60, 24);
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    render(&mut console, start, "");
    console.key(KeyCode::Char('R').into(), &mut notice, || {});
    console.paste("Draft\r\n\r\nFinish here", &mut notice);

    let tiny = render(&mut console, (60, 3), "");
    assert!(tiny.contains("Finish here▏"), "{tiny}");
    assert!(!tiny.contains("Panel"), "{tiny}");
    console.key(KeyCode::PageDown.into(), &mut notice, || {});
    let tiny_split = render(&mut console, (60, 4), "");
    assert!(
        tiny_split.lines().nth(1).unwrap().starts_with("Panel 00"),
        "{tiny_split}"
    );
    assert!(tiny_split.contains("Finish here▏"), "{tiny_split}");
    console.key(
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::SHIFT),
        &mut notice,
        || {},
    );
    assert_eq!(render(&mut console, (60, 4), ""), tiny_split);
    console.key(KeyCode::PageDown.into(), &mut notice, || {});
    let next = render(&mut console, (60, 4), "");
    assert!(
        next.lines().nth(1).unwrap().starts_with("Panel 01"),
        "{next}"
    );
    assert!(next.contains("Finish here▏"), "{next}");

    assert_eq!(render(&mut console, (60, 3), ""), tiny);
    console.key(KeyCode::PageUp.into(), &mut notice, || {});
    assert_eq!(render(&mut console, (60, 4), ""), next);

    console.displayed = Instant::now() - STALE_AFTER;
    let warned = render(&mut console, (120, 5), "");
    assert!(warned.lines().nth(1).unwrap().starts_with('!'), "{warned}");
    assert!(
        warned.lines().nth(2).unwrap().starts_with("Panel 01"),
        "{warned}"
    );
    for _ in 0..14 {
        console.key(KeyCode::PageDown.into(), &mut notice, || {});
    }
    let bottom = render(&mut console, (120, 5), "");
    assert!(
        bottom.lines().nth(2).unwrap().starts_with("Panel 11"),
        "{bottom}"
    );
    console.displayed = Instant::now();
    let unwarned = render(&mut console, (120, 5), "");
    assert!(
        unwarned.lines().nth(1).unwrap().starts_with("Panel 10"),
        "{unwarned}"
    );
    let enlarged = render(&mut console, (200, 30), "");
    assert!(
        enlarged.lines().nth(1).unwrap().starts_with("Panel 00"),
        "{enlarged}"
    );
    assert!(
        enlarged.contains("Panel 11") && enlarged.contains("Finish here▏"),
        "{enlarged}"
    );
    let shrunk = render(&mut console, (60, 4), "");
    assert!(
        shrunk.lines().nth(1).unwrap().starts_with("Panel 00"),
        "{shrunk}"
    );
    assert!(matches!(
        console.key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut notice,
            || {}
        ),
        Input::Quit
    ));
}

#[test]
fn detail_scroll_clamps_when_a_delayed_review_read_shortens_the_same_item() {
    let mut console = Console::default();
    let mut notice = String::new();
    let mut original = review("roads/bridges", "Repair west pier");
    original.body = "Work at the pier\n".repeat(20);
    publish(&mut console, vec![original.clone()], false);
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    let size = (60, 19);
    render(&mut console, size, "");
    for _ in 0..6 {
        console.key(KeyCode::Char('J').into(), &mut notice, || {});
    }
    let scrolled = render(&mut console, size, "");
    assert_eq!(
        first_detail_line(&scrolled, "── Pull request"),
        "Work at the pier"
    );
    let mut other = review("roads/tunnels", "Inspect east ramp");
    other.since = original.since + Duration::from_secs(1);
    publish(&mut console, vec![other.clone(), original.clone()], false);
    let reordered = render(&mut console, size, "");
    assert!(
        selected_row(&reordered).contains("roads/bridges"),
        "{reordered}"
    );
    assert_eq!(
        first_detail_line(&reordered, "── Pull request"),
        "Work at the pier"
    );
    original.body = "One\nTwo\nThree\nFour\nFive".into();
    publish(&mut console, vec![other, original.clone()], false);
    let clamped = render(&mut console, size, "");
    assert_eq!(
        first_detail_line(&clamped, "── Pull request"),
        "Repair west pier"
    );
    assert!(
        clamped.lines().any(|line| line.starts_with("Five")),
        "{clamped}"
    );
    original.body = "One".into();
    publish(&mut console, vec![original], false);
    let fits = render(&mut console, size, "");
    assert_eq!(
        first_detail_line(&fits, "── Pull request"),
        "roads/bridges #42"
    );
    console.key(KeyCode::Char('J').into(), &mut notice, || {});
    assert_eq!(
        first_detail_line(&render(&mut console, size, ""), "── Pull request"),
        "roads/bridges #42"
    );
}

#[test]
fn tiny_needs_panes_keep_an_unrenderable_selection_inert() {
    let mut console = Console::default();
    let mut notice = String::new();
    apply_messages(
        &mut console,
        [message("roads-east", 1, 20, "Inspect the bridge")],
    );
    console.key(KeyCode::Tab.into(), &mut notice, || {});
    let visible = render(&mut console, (60, 24), "");
    assert!(visible.contains("Inspect the bridge"), "{visible}");
    for size in [(1, 1), (3, 8), (11, 24), (119, 5), (120, 4)] {
        let frame = render(&mut console, size, "");
        assert!(
            !frame.contains("Inspect the bridge") && !frame.contains("e done"),
            "{frame}"
        );
        console.key(KeyCode::Char('e').into(), &mut notice, || {
            panic!("hidden message acknowledged")
        });
        console.key(KeyCode::Char('R').into(), &mut notice, || {});
        assert_eq!(render(&mut console, size, ""), frame);
    }
    let visible_again = render(&mut console, (60, 24), "");
    assert!(
        selected_row(&visible_again).contains("Inspect the bridge"),
        "{visible_again}"
    );
}

#[test]
fn local_age_starts_at_two_intervals_and_ticks_from_the_display_time() {
    let console = Console::default();
    let threshold = console.displayed + 2 * REFRESH;
    assert_eq!(console.stale_age(threshold - Duration::from_nanos(1)), None);
    assert_eq!(console.stale_age(threshold), Some(4));
    let later = threshold + Duration::from_millis(1900);
    assert_eq!(console.stale_age(later), Some(5));
    assert_eq!(
        console.next_header_change(later),
        threshold + Duration::from_secs(2)
    );
}

#[test]
fn a_resize_after_drawing_blocks_y_until_confirmation_is_drawn_again() {
    let mut console = Console {
        focus: Pane::Needs,
        ..Console::default()
    };
    let review = review("roads/bridges", "Repair west pier");
    let wide = (120, 36);
    let narrow = (60, 24);
    show_confirmation(&mut console, &review);
    render(&mut console, wide, "");
    let Some(confirmation) = &console.confirmation else {
        panic!("expected merge confirmation");
    };
    assert!(confirmation.accepts_at(Some(wide), false));
    assert!(!confirmation.accepts_at(Some(narrow), false));
    assert!(!confirmation.accepts_at(None, false));

    render(&mut console, narrow, "");
    let Some(confirmation) = &console.confirmation else {
        panic!("expected merge confirmation after resize");
    };
    assert!(confirmation.accepts_at(Some(narrow), false));

    let below_fence = render(&mut console, (45, 24), "");
    assert!(
        below_fence.contains("Method: merge") && !below_fence.contains("y merge"),
        "{below_fence}"
    );
    assert!(render(&mut console, (46, 24), "").contains("y merge"));
}

#[test]
fn read_progress_leaves_an_armed_confirmation_in_place() {
    let mut console = Console {
        focus: Pane::Needs,
        ..Console::default()
    };
    let review = review("roads/bridges", "Repair west pier");
    publish(&mut console, vec![review.clone()], false);
    show_confirmation(&mut console, &review);
    let size = (60, 24);
    let old = render(&mut console, size, "");
    let now = Instant::now();
    console.local_progress.start(now - Duration::from_secs(1));
    console.reviews.progress.start(now - Duration::from_secs(1));
    let reading = render(&mut console, size, "");
    assert!(
        (reading.contains("Local reading") || reading.contains("Local…"))
            && (reading.contains("Reviews reading") || reading.contains("Reviews…")),
        "{reading}"
    );
    assert_eq!(
        old.split_once('\n').unwrap().1,
        reading.split_once('\n').unwrap().1
    );
    assert!(reading.contains("y merge"), "{reading}");
    let mut requested = false;
    console.confirm(
        KeyCode::Char('y').into(),
        &mut String::new(),
        || Some(size),
        |_, _, _| {
            requested = true;
            Err("test merge")
        },
    );
    assert!(requested, "a progress-only repaint disarmed y");
}

#[test]
fn a_new_warning_blocks_y_before_repaint_and_disarms_the_clipped_confirmation() {
    let mut console = Console {
        focus: Pane::Needs,
        ..Console::default()
    };
    let review = review("roads/bridges", "Repair west pier");
    publish(&mut console, vec![review.clone()], false);
    show_confirmation(&mut console, &review);
    let size = (5..=24)
        .map(|height| (60, height))
        .find(|&size| render(&mut console, size, "").contains("y merge"))
        .expect("the complete confirmation fits at 60×24");
    let try_y_before_repaint = |console: &mut Console| {
        let mut requested = false;
        let input = console.confirm(
            KeyCode::Char('y').into(),
            &mut String::new(),
            || Some(size),
            |_, _, _| {
                requested = true;
                Err("test merge")
            },
        );
        assert!(!requested, "y requested a merge after the warning changed");
        assert!(matches!(input, Input::Handled));
        assert!(console.confirmation.is_some());
    };

    console.displayed -= Duration::from_secs(12);
    try_y_before_repaint(&mut console);
    let stale = render(&mut console, size, "");
    assert!(
        stale.contains("s old")
            && stale.contains("Widen or enlarge to confirm")
            && !stale.contains("y merge"),
        "{stale}"
    );

    console.apply(local::Local::default());
    assert!(render(&mut console, size, "").contains("y merge"));

    let mut unavailable = local::Local::default();
    unavailable.needs.unavailable.push("roads-west".into());
    console.apply(unavailable);
    try_y_before_repaint(&mut console);
    let partial = render(&mut console, size, "");
    assert!(
        partial.contains("! inbox unavailable: roads-west"),
        "{partial}"
    );
    assert!(!partial.contains("y merge"), "{partial}");
}

#[test]
fn a_refreshed_head_keeps_the_selected_review_and_invalidates_its_confirmation() {
    let size = (60, 24);
    let mut console = Console {
        focus: Pane::Needs,
        ..Console::default()
    };
    let original = review("roads/bridges", "Repair west pier");
    let other = review("roads/tunnels", "Inspect east ramp");
    publish(&mut console, vec![original.clone(), other.clone()], false);
    show_confirmation(&mut console, &original);
    console.displayed -= Duration::from_secs(5);
    assert!(render(&mut console, size, "").contains("y merge"));

    let mut changed = original.clone();
    changed.head = "99cd413a699767f1e37719fea9150e31788b8afe".into();
    publish(&mut console, vec![other, changed.clone()], false);
    let text = render(&mut console, size, "");
    assert!(
        text.contains("PR changed") && !text.contains("y merge") && text.contains("s old"),
        "{text}"
    );
    assert!(
        text.contains(&original.head) && !text.contains(&changed.head),
        "{text}"
    );

    let mut notice = String::new();
    for key in ['y', 'n'] {
        assert!(matches!(
            console.key(
                KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE),
                &mut notice,
                || {}
            ),
            Input::Handled
        ));
    }
    let text = render(&mut console, size, &notice);
    let selected = text.lines().find(|line| line.starts_with('>')).unwrap();
    assert!(selected.contains("roads/bridges"), "{text}");
}

#[test]
fn a_complete_refresh_removes_the_incomplete_notice_and_preserves_action_feedback() {
    for size in [(120, 36), (60, 24)] {
        let mut console = Console {
            focus: Pane::Needs,
            ..Console::default()
        };
        publish(&mut console, Vec::new(), true);
        let text = render(&mut console, size, "clipboard copy requested");
        assert_eq!(
            text.matches("GitHub reviews may be missing").count(),
            1,
            "{text}"
        );
        assert!(
            text.contains("No items found") && text.contains("clipboard copy requested"),
            "{text}"
        );
        assert!(
            text.lines().any(
                |row| row.starts_with(" Reviews · ") && row.contains("reviews may be missing")
            ),
            "{text}"
        );

        let original = review("roads/bridges", "Repair west pier");
        publish(&mut console, vec![original], false);
        let text = render(&mut console, size, "");
        assert!(!text.contains("reviews may be missing"), "{text}");
        assert!(
            text.contains("Repair west pier") && text.contains("tab tree"),
            "{text}"
        );
    }
}

#[test]
fn an_empty_needs_list_does_not_give_the_all_clear_while_local_data_is_stale() {
    let mut console = Console {
        focus: Pane::Needs,
        ..Console::default()
    };
    let size = (60, 24);
    publish(&mut console, Vec::new(), false);
    console.displayed -= Duration::from_millis(12_250);
    let stale = render(&mut console, size, "Message acknowledged");
    console.apply(local::Local::default());
    let fresh = render(&mut console, size, "");

    assert!(stale.contains("s old"), "{stale}");
    assert!(stale.contains("Message acknowledged"), "{stale}");
    assert!(
        stale.contains("No items found") && !stale.contains("Nothing needs you"),
        "{stale}"
    );
    assert!(
        fresh.contains("Nothing needs you") && !fresh.contains("s old"),
        "{fresh}"
    );
}

#[test]
fn an_unreadable_inbox_keeps_an_empty_list_from_giving_the_all_clear() {
    let mut console = Console {
        focus: Pane::Needs,
        ..Console::default()
    };
    let size = (60, 24);
    publish(&mut console, Vec::new(), false);
    let mut local = local::Local::default();
    local.needs.unavailable.push("roads-west".into());
    console.apply(local);
    let partial = render(&mut console, size, "");
    console.apply(local::Local::default());
    let recovered = render(&mut console, size, "");

    assert!(
        partial.contains("! inbox unavailable: roads-west")
            && partial.contains("No items found")
            && !partial.contains("Nothing needs you"),
        "{partial}"
    );
    assert!(
        recovered.contains("Nothing needs you") && !recovered.contains("inbox partial"),
        "{recovered}"
    );
}

#[test]
fn an_incomplete_local_read_qualifies_zero_even_without_room_for_progress() {
    use crate::tui::refresh_progress::Outcome;

    let mut console = Console {
        focus: Pane::Needs,
        ..Console::default()
    };
    publish(&mut console, Vec::new(), false);
    let now = Instant::now();
    for outcome in [Outcome::Partial, Outcome::Failed] {
        console.local_progress.finish(now, outcome);
        let narrow = render(&mut console, (20, 24), "");
        let header = narrow.lines().next().unwrap();
        assert!(header.ends_with("[Needs you 0?]"), "{narrow}");
        assert!(narrow.contains("No items found"), "{narrow}");
        console.local_progress.start(now - Duration::from_secs(1));
        let retrying = render(&mut console, (60, 24), "");
        assert!(retrying.contains("[Needs you 0?]"), "{retrying}");
        assert!(retrying.contains("No items found"), "{retrying}");

        console.local_progress.finish(now, Outcome::Complete);
        let recovered = render(&mut console, (60, 24), "");
        assert!(recovered.contains("[Needs you 0]"), "{recovered}");
        assert!(recovered.contains("Nothing needs you"), "{recovered}");
        console.local_progress.start(now - Duration::from_secs(1));
        let busy = render(&mut console, (60, 24), "");
        assert!(
            busy.contains("Local reading") || busy.contains("Local…"),
            "{busy}"
        );
        assert!(
            busy.contains("[Needs you 0]") && busy.contains("Nothing needs you"),
            "{busy}"
        );
    }

    publish(&mut console, Vec::new(), true);
    let mut snapshot = local::Local::default();
    snapshot.needs.unavailable.push("roads-west".into());
    console.apply(snapshot);
    console.local_progress.finish(now, Outcome::Partial);
    let combined = render(&mut console, (60, 24), "");
    assert!(
        combined.contains("[Needs you 0?]  reviews partial  inbox partial")
            && combined.contains("! inbox unavailable: roads-west"),
        "{combined}"
    );
}

#[test]
fn a_delayed_review_search_after_the_first_result_shows_reading_and_then_settles() {
    let mut console = Console {
        focus: Pane::Needs,
        ..Console::default()
    };
    let size = (60, 24);
    publish(
        &mut console,
        vec![review("roads/bridges", "Repair west pier")],
        false,
    );
    let release = hold_read(
        &mut console.reviews,
        vec![review("roads/bridges", "Inspect west pier")],
    );
    console
        .reviews
        .progress
        .start(Instant::now() - Duration::from_secs(1));
    console.refresh_reviews();
    let reading = render(&mut console, size, "");
    let busy = |header: &str| header.contains("Reviews reading") || header.contains("Reviews…");
    assert!(busy(reading.lines().next().unwrap()), "{reading}");
    assert!(
        selected_row(&reading).contains("roads/bridges #42")
            && reading.contains("Repair west pier"),
        "{reading}"
    );
    assert!(!reading.contains("reviews unknown"), "{reading}");

    release();
    console.refresh_reviews();
    let settled = render(&mut console, size, "");
    let header = settled.lines().next().unwrap();
    assert!(!busy(header), "{settled}");
    assert!(
        regex::Regex::new(r"\bReviews [0-9]+s\b")
            .unwrap()
            .is_match(header)
            && selected_row(&settled).contains("roads/bridges #42")
            && settled.contains("Inspect west pier"),
        "{settled}"
    );
}

#[test]
fn a_later_review_poll_keeps_the_last_result_visible_until_its_outcome() {
    let mut console = Console {
        focus: Pane::Needs,
        ..Console::default()
    };
    let size = (60, 24);
    disconnect_read(&mut console.reviews);
    console.refresh_reviews();
    let failed = render(&mut console, size, "");
    let tight = render(&mut console, (26, 9), "");
    let release = hold_empty_read(&mut console.reviews);
    console.refresh_reviews();
    let retrying = render(&mut console, size, "");
    release();
    console.refresh_reviews();
    let recovered = render(&mut console, size, "");
    let release = hold_empty_read(&mut console.reviews);
    console.refresh_reviews();
    let polling = render(&mut console, size, "");
    release();

    for frame in [failed, retrying] {
        assert!(
            frame.contains("reviews partial")
                && frame.contains("Retrying in a minute")
                && frame.contains("No items found")
                && !frame.contains("reviews unknown")
                && !frame.contains("Nothing needs you"),
            "{frame}"
        );
    }
    for frame in [recovered, polling] {
        assert!(
            frame.contains("Nothing needs you")
                && !frame.contains("reviews unknown")
                && !frame.contains("reviews partial"),
            "{frame}"
        );
    }
    assert!(
        tight.contains("[Needs you 0] partial") && tight.contains("Reviews · Retrying"),
        "{tight}"
    );
}

#[test]
fn a_tight_header_never_shows_a_bare_incomplete_count_or_a_clipped_number() {
    for (count, digits) in [(0, 1), (12, 2)] {
        for (focus, close) in [(Pane::Tree, ""), (Pane::Needs, "]")] {
            let mut console = Console {
                focus,
                ..Console::default()
            };
            apply_messages(
                &mut console,
                (1..=count).map(|seq| message("roads-east", seq, 20, "Inspect the pier")),
            );

            for (cue, compact_width) in [("unknown", 25 + digits), ("partial", 25 + digits)] {
                let compact = render(&mut console, (compact_width, 24), "");
                let below = render(&mut console, (compact_width - 1, 24), "");
                let marked = render(&mut console, (18 + digits, 24), "");
                let omitted = render(&mut console, (17 + digits, 24), "");
                for (frame, suffix) in [
                    (&compact, format!("Needs you {count}{close} {cue}")),
                    (&below, format!("Needs you {count}?{close}")),
                    (&marked, format!("Needs you {count}?{close}")),
                    (&omitted, format!("Needs you{close}")),
                ] {
                    let tabs = frame.lines().next().unwrap().trim_end();
                    assert!(tabs.ends_with(&suffix), "expected {suffix:?} in {tabs:?}");
                    if focus == Pane::Tree {
                        assert!(tabs.starts_with("[Tree]"), "{tabs}");
                    } else {
                        assert!(tabs.contains("[Needs you"), "{tabs}");
                    }
                }
                publish(&mut console, vec![], cue == "unknown");
            }

            let fresh = render(&mut console, (17 + digits, 24), "");
            let tabs = fresh.lines().next().unwrap().trim_end();
            assert!(
                tabs.ends_with(&format!("Needs you {count}{close}")),
                "{fresh}"
            );
            let clipped = render(&mut console, (16 + digits, 24), "");
            let tabs = clipped.lines().next().unwrap().trim_end();
            assert!(tabs.ends_with(&format!("Needs you{close}")), "{clipped}");
            if count == 0 && focus == Pane::Needs {
                let expanded = render(&mut console, (60, 24), "");
                assert!(expanded.contains("Nothing needs you"), "{expanded}");
            }
        }
    }
}

#[test]
fn both_incomplete_sources_stay_distinguishable_before_full_warnings_fit() {
    for focus in [Pane::Tree, Pane::Needs] {
        let mut console = Console {
            focus,
            ..Console::default()
        };
        let mut snapshot = local::Local::default();
        snapshot.needs.unavailable = vec!["roads-west".into()];
        console.apply(snapshot);

        for (short, full) in [
            (
                "  unknown  inbox partial",
                "  reviews unknown  inbox partial",
            ),
            (
                "  reviews, inbox partial",
                "  reviews partial  inbox partial",
            ),
        ] {
            let count = if focus == Pane::Tree { "0" } else { "0]" };
            for (width, warning) in [(40, " partial"), (46, short), (70, full)] {
                let frame = render(&mut console, (width, 24), "");
                let tabs = frame.lines().next().unwrap().trim_end();
                assert!(
                    tabs.contains(&format!("Needs you {count}{warning}")),
                    "{width} columns: {tabs}"
                );
                assert!(tabs.contains(warning), "{tabs}");
                assert_eq!(
                    frame.lines().nth(1).unwrap().trim_end(),
                    "! inbox unavailable: roads-west"
                );
            }
            publish(&mut console, vec![], true);
        }
    }
}

#[test]
fn a_narrow_header_keeps_the_known_count_and_warnings_ahead_of_inbox_names() {
    let mut console = Console::default();
    let mut snapshot = local::Local::default();
    snapshot.needs.unavailable = vec![
        "bay-ア\u{1b}\u{202e}\n航路工事検査・east".into(),
        "north\tpier\nworks".into(),
    ];
    snapshot
        .needs
        .items
        .push(message("roads-east", 1, 20, "Inspect the pier"));
    console.apply(snapshot);
    let size = (60, 24);
    let pending = render(&mut console, size, "");
    publish(
        &mut console,
        vec![review("roads/bridges", "Repair the deck")],
        true,
    );
    console.displayed -= Duration::from_secs(12);
    let tree = render(&mut console, (60, 24), "");
    console.key(KeyCode::Tab.into(), &mut String::new(), || {});
    let needs = render(&mut console, size, "Message acknowledged");
    let narrow = render(&mut console, (30, 24), "");
    let wide = render(&mut console, (120, 36), "");

    for (frame, count, qualification) in [
        (&pending, "Needs you 1", "reviews unknown"),
        (&tree, "Needs you 2", "reviews partial"),
        (&needs, "[Needs you 2]", "reviews partial"),
    ] {
        let header = frame.lines().next().unwrap();
        assert!(
            header.contains(count)
                && header.contains(qualification)
                && header.contains("inbox partial"),
            "{frame}"
        );
    }
    let clipped = tree.lines().nth(1).unwrap();
    assert!(
        clipped.starts_with("! data 12s old · inbox unavailable")
            && clipped.contains("bay-ア")
            && clipped.trim_end().ends_with('…'),
        "{tree}"
    );
    let wider = wide.lines().nth(1).unwrap();
    assert!(
        wider.contains("bay-ア") && wider.trim_end().ends_with("east, north pier works"),
        "{wide}"
    );
    assert!(
        needs.contains("Repair the deck")
            && needs.contains("Inspect the pier")
            && needs.contains("Message acknowledged"),
        "{needs}"
    );
    let header = narrow.lines().next().unwrap();
    assert!(
        header.contains("[Needs you 2]") && header.contains("partial"),
        "{narrow}"
    );
}

#[test]
fn the_warning_keeps_both_causes_and_fits_names_by_terminal_cells() {
    let mut console = Console::default();
    let mut snapshot = local::Local::default();
    snapshot.needs.unavailable.push("bay-橋".into());
    console.apply(snapshot);
    console.displayed -= Duration::from_secs(12);

    for (width, expected) in [
        (42, "! data 12s old · inbox unavailable: bay-橋"),
        (41, "! data 12s old · inbox unavailable: bay-…"),
        (33, "! 12s old · inbox partial"),
        (15, "! stale · inbox"),
        (11, "! old/inbox"),
    ] {
        let frame = render(&mut console, (width, 24), "");
        // TestBackend leaves a separate space in the second cell of 橋.
        assert_eq!(
            frame.lines().nth(1).unwrap().trim_end(),
            expected,
            "{frame}"
        );
    }
}
