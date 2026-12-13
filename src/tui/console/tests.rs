//! Render the console after controlled review refreshes and terminal resizes.

use ratatui::{Terminal, backend::TestBackend};

use super::*;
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
