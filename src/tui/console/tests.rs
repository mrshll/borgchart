//! Render and drive the console with controlled snapshots.

use ratatui::{Terminal, backend::TestBackend};

use super::*;
use crate::bus::{SCHEMA, record::Record};
use crate::tui::reviews::tests::{complete_read, review};

fn render(console: &mut Console, (width, height): (u16, u16), notice: &str) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            console.draw(frame, &[], false, notice, false, |_, _| {});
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
    Need::Message(Message {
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
    })
}

fn apply_messages(console: &mut Console, items: impl IntoIterator<Item = Need>) {
    let mut snapshot = local::Local::default();
    snapshot.needs.items.extend(items);
    snapshot.needs.sort_local();
    console.apply(snapshot);
}

fn selected_row(frame: &str) -> &str {
    frame.lines().find(|line| line.starts_with("│>")).unwrap()
}

#[test]
fn refresh_removals_follow_surviving_neighbours_when_a_tree_moves() {
    let mut console = Console::default();
    let newest = message("roads-east", 1, 50, "Approve the east ramp");
    let second = message("roads-east", 2, 40, "Check the east deck");
    let oldest = message("roads-east", 3, 10, "Inspect the east pier");
    let west = message("roads-west", 4, 30, "Survey the west pier");
    let north = message("roads-north", 5, 20, "Visit the north pier");
    let size = (60, 24);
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
    let frame = render(&mut console, (60, 24), "");
    let actual: Vec<_> = frame
        .lines()
        .skip_while(|row| !row.starts_with("│>"))
        .step_by(2)
        .take(samples.len())
        .map(|row| row.strip_prefix('│').unwrap()[7..].trim_end_matches([' ', '│']))
        .collect();
    assert_eq!(actual, samples.map(|(_, expected)| expected));
}

#[test]
fn paging_through_repeated_headings_keeps_selection_visible_and_pages_reachable() {
    const COUNT: usize = 9;
    let number =
        |row: &str| -> Option<usize> { row.split_once("Survey marker ")?.1.get(..2)?.parse().ok() };
    for height in [8, 12, 13, 14] {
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
            let mut visible: Vec<_> = frame.lines().filter_map(number).collect();
            for _ in 0..COUNT {
                if selected == end {
                    break;
                }
                console.key(key.into(), &mut notice, || {});
                let next = render(&mut console, (60, height), "");
                let target = number(selected_row(&next)).unwrap();
                let next_visible: Vec<_> = next.lines().filter_map(number).collect();
                assert!(
                    target.abs_diff(end) < selected.abs_diff(end),
                    "{frame}\n{next}"
                );
                if height == 8 {
                    assert_eq!(next_visible, [target], "{next}");
                    assert_eq!(target.abs_diff(selected), 1, "{frame}\n{next}");
                } else {
                    assert!(
                        next_visible.iter().any(|i| visible.contains(i))
                            || (height == 12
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
    console.modal = Some(Modal::Merge(Confirmation {
        review: Box::new(review.clone()),
        method: ReviewMergeMethod::default(),
        drawn_at: None,
        stale: false,
    }));
}

#[test]
fn local_age_starts_at_two_intervals_and_ticks_from_the_display_time() {
    let console = Console::default();
    let threshold = console.displayed + 2 * REFRESH;
    assert_eq!(console.stale_age(threshold - Duration::from_nanos(1)), None);
    assert_eq!(console.stale_age(threshold), Some(4));
    let later = threshold + Duration::from_millis(1900);
    assert_eq!(console.stale_age(later), Some(5));
    assert_eq!(console.next_age(later), threshold + Duration::from_secs(2));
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
    let Some(Modal::Merge(confirmation)) = &console.modal else {
        panic!("expected merge confirmation");
    };
    assert!(confirmation.accepts_at(Some(wide)));
    assert!(!confirmation.accepts_at(Some(narrow)));
    assert!(!confirmation.accepts_at(None));

    render(&mut console, narrow, "");
    let Some(Modal::Merge(confirmation)) = &console.modal else {
        panic!("expected merge confirmation after resize");
    };
    assert!(confirmation.accepts_at(Some(narrow)));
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
    assert!(render(&mut console, size, "").contains("y:merge"));

    let mut changed = original.clone();
    changed.head = "99cd413a699767f1e37719fea9150e31788b8afe".into();
    publish(&mut console, vec![other, changed.clone()], false);
    let text = render(&mut console, size, "");
    assert!(
        text.contains("PR changed") && !text.contains("y:merge") && text.contains("s old"),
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
    let selected = text.lines().find(|line| line.starts_with("│>")).unwrap();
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
            text.contains("Nothing needs you") && text.contains("clipboard copy requested"),
            "{text}"
        );
        assert!(
            text.lines().any(
                |row| row.starts_with("│ Reviews · ") && row.contains("reviews may be missing")
            ),
            "{text}"
        );

        let original = review("roads/bridges", "Repair west pier");
        publish(&mut console, vec![original], false);
        let text = render(&mut console, size, "");
        assert!(!text.contains("reviews may be missing"), "{text}");
        assert!(
            text.contains("Repair west pier") && text.contains("tab/shift-tab:switch"),
            "{text}"
        );
    }
}
