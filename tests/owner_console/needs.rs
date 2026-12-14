//! Navigate and act on the sectioned Needs you list in a private terminal.

use super::refresh::{ReadGate, needs_rows};
use super::*;

fn selected(text: &str) -> &str {
    needs_rows(text)
        .find(|row| row.starts_with('>'))
        .unwrap_or("")
}

#[test]
fn tree_sections_follow_their_newest_message_without_losing_the_selected_request() {
    let roads = Roads::new();
    let east = roads.create("east");
    let west = roads.create("west");
    let send = |tree, body, at| {
        let id = roads.send(tree, "lead-owl", "external:owner", body, &[]);
        roads.set_message_time(tree, &id, at);
        id
    };
    send(&east, "Inspect the east pier", "2026-01-01T12:00:00Z");
    send(&west, "Survey the west pier", "2026-01-02T12:00:00Z");
    let (gate, screen) = ReadGate::with_command(&roads.env, roads.env.cmd(&["status", "-i"]));
    screen.show_needs();
    let initial = screen.wait("Inspect the east pier");
    assert_eq!(
        needs_rows(&initial).next().unwrap().trim(),
        "roads-west · 1",
        "{initial}"
    );
    assert!(
        selected(&initial).contains("Survey the west pier"),
        "{initial}"
    );

    let newest = send(&east, "Approve the east ramp", "2026-01-03T12:00:00Z");
    screen.keys(&["r"]);
    let moved = screen.wait_for("east section moved up", |text| {
        needs_rows(text)
            .next()
            .is_some_and(|row| row.contains("roads-east · 2"))
    });
    assert!(selected(&moved).contains("Survey the west pier"), "{moved}");
    assert!(
        moved.find("Inspect the east pier") < moved.find("roads-west · 1"),
        "{moved}"
    );

    // Acknowledge from the detail while local rereads are gated.
    screen.keys(&["g", "Enter"]);
    screen.wait("╭ > Message");
    gate.arm("before-ack", "list-windows");
    screen.keys(&["r"]);
    gate.entered("before-ack");
    gate.arm("after-ack", "list-windows");
    screen.keys(&["e"]);
    gate.entered("after-ack");
    let removed = screen.wait("acknowledged roads-east");
    assert_eq!(
        needs_rows(&removed).next().unwrap().trim(),
        "roads-west · 1",
        "{removed}"
    );
    assert!(!removed.contains("Approve the east ramp"), "{removed}");
    assert!(
        selected(&removed).contains("Inspect the east pier"),
        "{removed}"
    );
    assert_eq!(roads.record(&east, &newest)["acked"], true);
    gate.release("after-ack");
    screen.close();
}

fn marker_number(row: &str) -> Option<usize> {
    row.split_once("Survey marker ")?.1.get(..2)?.parse().ok()
}

fn items(text: &str) -> Vec<usize> {
    needs_rows(text).filter_map(marker_number).collect()
}

fn marker_on_complete_page(text: &str, width: usize, height: usize) -> Option<usize> {
    if !needs_panel_fills_frame(text, width, height)
        || needs_rows(text).filter(|row| row.starts_with('>')).count() != 1
    {
        return None;
    }
    let marker = marker_number(selected(text))?;
    let visible = items(text);
    let range = format!(" {}–{} of 40 ", visible.first()? + 1, visible.last()? + 1);
    // A pane capture may have the new selection and rows above the old range.
    let border = text.lines().rev().nth(2)?;
    (border.contains(&range) && visible.windows(2).all(|pair| pair[0] + 1 == pair[1]))
        .then_some(marker)
}

#[test]
fn previews_keep_labels_and_cells_while_details_and_reply_keep_explicit_lines() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let wide_word = "橋".repeat(31);
    let narrow_word = "e\u{301}".repeat(47);
    let body = format!("NEED:   {narrow_word} next\n\n{wide_word}\nTail");
    for (i, text) in [&*body, "NEED:", "need: lower case", "Review: west deck"]
        .into_iter()
        .enumerate()
    {
        let id = roads.send(&tree, "lead-owl", "external:owner", text, &[]);
        roads.set_message_time(&tree, &id, &format!("2020-01-01T12:00:{:02}Z", 59 - i));
    }
    let mut command = roads.env.cmd(&["status", "-i"]);
    command.env("NO_COLOR", "1");
    let screen = Screen::open(&roads.env, &command, "60", "24");
    screen.show_needs();
    let list = screen.wait("Review: west deck");
    let rows: Vec<_> = needs_rows(&list).collect();
    assert_eq!(
        rows[1].trim_end(),
        format!(">999+  {narrow_word}"),
        "{list}"
    );
    assert_eq!(rows[2].trim(), "next …+2", "{list}");
    assert_eq!(rows[3].trim(), "999+", "{list}");
    assert!(rows[4].trim().is_empty(), "{list}");
    assert!(
        rows[5].contains("need: lower case") && rows[7].contains("Review: west deck"),
        "{list}"
    );

    screen.keys(&["Enter"]);
    let detail = screen.wait_for("full message with the last explicit line", |text| {
        text.contains("╭ > Message") && text.lines().any(|row| row.starts_with("│Tail"))
    });
    let detail_rows: Vec<_> = detail
        .lines()
        .map(|row| row.trim_matches('│').trim_end())
        .collect();
    let wide_line = detail_rows
        .iter()
        .position(|row| *row == "橋".repeat(29))
        .unwrap();
    assert_eq!(
        detail_rows[wide_line - 1..wide_line + 3],
        ["", &"橋".repeat(29), "橋橋", "Tail"],
        "{detail}"
    );
    assert!(detail.contains("NEED:   "), "{detail}");

    screen.keys(&["R"]);
    screen.wait("╭ > Reply");
    screen.paste(&format!("{wide_word}\n\nDraft"));
    let reply = screen.wait("Draft▏");
    let reply_rows: Vec<_> = reply
        .lines()
        .map(|row| row.trim_matches('│').trim_end())
        .collect();
    let draft = reply_rows.iter().position(|row| *row == "Draft▏").unwrap();
    assert_eq!(
        reply_rows[draft - 3..draft],
        [&"橋".repeat(29), "橋橋", ""],
        "{reply}"
    );
    screen.keys(&["Escape"]);
    screen.wait("╭ > Message");
    screen.keys(&["Escape"]);
    screen.wait("enter:details");
    screen.close();
}

#[test]
fn forty_needs_stay_reachable_with_overlapping_pages_across_sections_and_resize() {
    let roads = Roads::new();
    for (index, name) in ["east", "west", "north", "south"].into_iter().enumerate() {
        let tree = roads.create(name);
        for n in index * 10..index * 10 + 10 {
            let id = roads.send(
                &tree,
                "lead-owl",
                "external:owner",
                &format!("Survey marker {n:02}"),
                &[],
            );
            roads.set_message_time(&tree, &id, &format!("2026-01-01T12:00:{:02}Z", 59 - n));
        }
    }
    let screen = Screen::open(&roads.env, &roads.env.cmd(&["status", "-i"]), "60", "24");
    screen.show_needs();
    let wait_selected = |n, width, height| {
        screen.wait_for(
            &format!("marker {n:02} selected on a complete {width}×{height} Needs page"),
            |text| marker_on_complete_page(text, width, height) == Some(n),
        )
    };
    let mut current = wait_selected(0, 60, 24);
    assert!(current.contains("1–8 of 40"), "{current}");
    let mut checked_gap = false;
    for (key, end) in [("PageDown", 39), ("PageUp", 0)] {
        let mut seen = std::collections::BTreeSet::new();
        let mut reached_end = false;
        for _ in 0..40 {
            let visible = items(&current);
            let rows: Vec<_> = needs_rows(&current).collect();
            let sections: Vec<_> = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.trim_start().starts_with("roads-"))
                .map(|(i, _)| i)
                .collect();
            assert_eq!(sections.first(), Some(&0), "{current}");
            for &heading in sections.iter().skip(1) {
                // The previous item's blank second row and the section gap.
                assert!(rows[heading - 3].contains("Survey marker"), "{current}");
                assert!(
                    rows[heading - 2..heading]
                        .iter()
                        .all(|row| row.trim().is_empty()),
                    "{current}"
                );
                checked_gap = true;
            }
            for (i, row) in rows.iter().enumerate().skip(2) {
                if row.contains("Survey marker") && !rows[i - 1].trim_start().starts_with("roads-")
                {
                    assert!(rows[i - 2].contains("Survey marker"), "{current}");
                }
            }
            seen.extend(visible.iter().copied());
            let mark = marker_number(selected(&current)).unwrap();
            if mark == end {
                reached_end = true;
                break;
            }
            screen.keys(&[key]);
            let next = screen
                .wait_for("page selection advances on a complete Needs page", |text| {
                    marker_on_complete_page(text, 60, 24).is_some_and(|next| next != mark)
                });
            assert!(
                items(&next).iter().any(|n| visible.contains(n)),
                "{current}\n{next}"
            );
            current = next;
        }
        assert!(reached_end, "{current}");
        assert_eq!(
            seen.into_iter().collect::<Vec<_>>(),
            (0..40).collect::<Vec<_>>()
        );
    }
    assert!(checked_gap, "paging should show more than one section");

    screen.keys(&["G"]);
    wait_selected(39, 60, 24);
    screen.keys(&["C-u"]);
    wait_selected(36, 60, 24);
    screen.keys(&["C-d"]);
    wait_selected(39, 60, 24);
    screen.keys(&["k"]);
    wait_selected(38, 60, 24);
    screen.call(&["resize-window", "-x", "60", "-y", "8"]);
    let short = wait_selected(38, 60, 8);
    assert_eq!(items(&short), [38], "{short}");
    screen.keys(&["PageDown"]);
    wait_selected(39, 60, 8);
    screen.call(&["resize-window", "-x", "200", "-y", "60"]);
    let wide = wait_selected(39, 200, 60);
    assert!(
        wide.contains("roads-south · 10") && wide.contains("17–40 of 40"),
        "{wide}"
    );
    screen.keys(&["Space"]);
    screen.wait_for("details for the selected item after resize", |text| {
        text.contains("╭ > Message") && text.lines().any(|row| row.starts_with("│Survey marker 39"))
    });
    screen.keys(&["Escape"]);
    wait_selected(39, 200, 60);
    screen.keys(&["g"]);
    let top = wait_selected(0, 200, 60);
    assert!(top.contains("1–24 of 40"), "{top}");
    screen.close();
}
