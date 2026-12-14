//! Navigate and act on the sectioned Needs you list in a private terminal.

use super::refresh::{ReadGate, needs_rows};
use super::*;

fn selected(text: &str) -> &str {
    needs_rows(text)
        .find(|row| row.starts_with('>'))
        .unwrap_or("")
}

fn reply_rows(text: &str, width: usize, height: usize) -> Option<(Vec<&str>, Vec<&str>)> {
    let mut rows: Vec<_> = text.lines().collect();
    if rows.len() != height || rows.pop()?.trim_end() != "enter send  esc cancel" {
        return None;
    }
    let bottom = rows.pop()?;
    let top = header_height(text);
    if width >= 120 {
        let (message, reply) = bottom.split_once('┴')?;
        if !message.starts_with("── Message")
            || !reply.starts_with("── Reply")
            || message.chars().count() != width.div_ceil(2) - 1
        {
            return None;
        }
        let (left, right): (Vec<_>, Vec<_>) = rows[top..]
            .iter()
            .map(|row| row.split_once('│'))
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .unzip();
        return Some((
            left.into_iter().map(str::trim_end).collect(),
            right.into_iter().map(str::trim_end).collect(),
        ));
    }
    let rule = top + (height - top - 1).div_ceil(2) - 1;
    if !rows.get(rule)?.starts_with("── Message") || !bottom.starts_with("── Reply") {
        return None;
    }
    Some((
        rows[top..rule].iter().map(|row| row.trim_end()).collect(),
        rows[rule + 1..].iter().map(|row| row.trim_end()).collect(),
    ))
}

#[test]
fn replying_keeps_the_full_message_beside_the_draft_across_the_split_breakpoint() {
    let roads = Roads::new();
    let tree = roads.create("east");
    roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        &format!("NEED: {}\n\nInspect the pier", "橋".repeat(56)),
        &[],
    );
    let screen = Screen::open(&roads.env, &roads.env.cmd(&["status", "-i"]), "120", "36");
    screen.show_needs();
    let on_message = |text: &str| {
        selected(text).contains('橋')
            && detail_rows(text, "Message").any(|row| row == "Inspect the pier")
    };
    // Each 橋 occupies two cells in the terminal.
    for (width, height, preview_cells, detail_cells) in [
        (120, 36, 50, 60),
        (119, 25, 110, 90),
        (121, 36, 52, 60),
        (200, 60, 90, 90),
        (240, 36, 110, 90),
    ] {
        screen.call(&[
            "resize-window",
            "-x",
            &width.to_string(),
            "-y",
            &height.to_string(),
        ]);
        let frame = screen.wait_for("split with the current message", |text| {
            needs_list_bottom(text, width, height).is_some()
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.ends_with("q quit"))
                && on_message(text)
        });
        let message_border = frame
            .lines()
            .position(|line| line.contains("── Message"))
            .unwrap();
        assert_eq!(
            message_border,
            if width < 120 { 12 } else { height - 2 },
            "{frame}"
        );
        let preview = selected(&frame).matches('橋').count() * 2;
        assert_eq!(preview, preview_cells, "{width} columns\n{frame}");
        let rows: Vec<_> = detail_rows(&frame, "Message").collect();
        let first = rows.iter().position(|row| row.starts_with('橋')).unwrap();
        assert_eq!(
            rows[first..first + 4],
            [
                &"橋".repeat(detail_cells / 2),
                &"橋".repeat(56 - detail_cells / 2),
                "",
                "Inspect the pier",
            ],
            "{width} columns\n{frame}"
        );
        screen.keys(&["R"]);
        screen.paste("Check the pier later");
        let reply = screen.wait_for("complete reply split with the draft and original", |text| {
            reply_rows(text, width, height).is_some_and(|(body, draft)| {
                body.contains(&"Inspect the pier") && draft.contains(&"Check the pier later▏")
            })
        });
        let (body, _) = reply_rows(&reply, width, height).unwrap();
        let original_width = match width {
            120 => 58,
            121 => 60,
            _ => 90,
        };
        assert_eq!(
            body[..5],
            [
                "NEED:",
                &"橋".repeat(original_width / 2),
                &"橋".repeat(56 - original_width / 2),
                "",
                "Inspect the pier",
            ],
            "{reply}"
        );
        let rule = reply.lines().nth_back(1).unwrap();
        assert!(
            rule.rsplit('┴')
                .next()
                .unwrap()
                .starts_with("── Reply to m1 · To roads-east/lead-owl "),
            "{reply}"
        );
        screen.keys(&["Escape"]);
        screen.wait_for("same selected message after cancelling reply", on_message);
    }
    screen.close();
}

#[test]
fn reply_pages_only_the_original_and_restores_the_scrolled_selection_after_send() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let mut original_body = String::from("NEED:   Inspect the bridge\n\n");
    original_body.push_str(
        &(0..28)
            .map(|i| format!("Deck panel {i:02}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let original = roads.send(&tree, "lead-owl", "external:owner", &original_body, &[]);
    roads.set_message_time(&tree, &original, "2026-01-01T00:00:00Z");
    let mut command = roads.env.cmd(&["status", "-i"]);
    command.env("BORGCHART_TEST_PUBLISH_SYNC_ERROR", "0000000004.json");
    let screen = Screen::open(&roads.env, &command, "60", "24");
    screen.show_needs();
    screen.wait_for("visible and actionable message", |text| {
        selected(text).contains("Inspect the bridge") && text.contains("e done")
    });
    screen.keys(&["J", "J", "J", "J", "R"]);
    screen.keys(&["Space", "Enter"]);
    screen.wait_for(
        "whitespace draft stays open without a send action",
        |text| {
            text.contains("NEED:   Inspect the bridge")
                && text.contains(" ▏")
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.trim_end() == "esc cancel")
        },
    );
    screen.keys(&["BSpace"]);
    screen.paste("!");
    screen.keys(&["Enter"]);
    screen.wait_for(
        "refused send leaves the original and the editable draft",
        |text| {
            text.contains("NEED:   Inspect the bridge")
                && text.contains("!▏")
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.starts_with("text may not start"))
        },
    );
    screen.keys(&["BSpace"]);
    let long_draft = "Earlier draft line\n".repeat(20) + "Inspection pending";
    screen.paste(&long_draft);
    screen.keys(&["Space", "J", "K", "R", "a", "q", "y", "x", "BSpace"]);
    let final_draft = long_draft + " JKRaqy";
    let reply_page = |first: &str, last: &str, position: &str| {
        screen.wait_for(&format!("complete reply page with {position}"), |text| {
            text.lines()
                .any(|row| row.starts_with("── Message ") && row.contains(position))
                && reply_rows(text, 60, 24).is_some_and(|(body, draft)| {
                    body.first() == Some(&first)
                        && body.last() == Some(&last)
                        && draft.last() == Some(&"Inspection pending JKRaqy▏")
                })
        })
    };
    reply_page(
        "NEED:   Inspect the bridge",
        "Deck panel 07",
        "1–10 of 30 · pgdn:more",
    );
    screen.keys(&["PageUp", "S-PageDown"]);
    screen.keys(&["PageDown"]);
    reply_page(
        "Deck panel 07",
        "Deck panel 16",
        "10–19 of 30 · pgup/dn:more",
    );
    screen.keys(&["PageDown", "PageDown", "PageDown", "PageDown"]);
    reply_page("Deck panel 18", "Deck panel 27", "21–30 of 30 · pgup:more");
    screen.keys(&["PageUp"]);
    reply_page(
        "Deck panel 09",
        "Deck panel 18",
        "12–21 of 30 · pgup/dn:more",
    );

    for (width, shows_range) in [(25, true), (24, false)] {
        screen.call(&["resize-window", "-x", &width.to_string()]);
        screen.wait_for("complete narrow reply page", |text| {
            text.lines().any(|row| {
                row.starts_with("── Message ")
                    && row.contains("12–21 of 31") == shows_range
                    && !row.contains(":more")
            }) && reply_rows(text, width, 24).is_some_and(|(body, draft)| {
                body.first() == Some(&"Deck panel 08")
                    && body.last() == Some(&"Deck panel 17")
                    && draft.last().is_some_and(|row| row.ends_with('▏'))
            })
        });
    }
    screen.call(&["resize-window", "-x", "60"]);
    reply_page(
        "Deck panel 09",
        "Deck panel 18",
        "12–21 of 30 · pgup/dn:more",
    );

    let newer = roads.send(&tree, "lead-owl", "external:owner", "Survey the ramp", &[]);
    screen.wait_for("refreshed count while composing", |text| {
        text.contains("Needs you 2")
            && reply_rows(text, 60, 24).is_some_and(|(body, draft)| {
                body.first() == Some(&"Deck panel 09")
                    && draft.last() == Some(&"Inspection pending JKRaqy▏")
            })
    });
    screen.keys(&["Enter"]);
    let restored = screen.wait_for("same scrolled detail after the reply commits", |text| {
        selected(text).contains("Inspect the bridge")
            && detail_rows(text, "Message").next() == Some("")
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("committed: m3"))
    });
    assert!(restored.contains("Survey the ramp"), "{restored}");
    assert!(!restored.contains("── Reply"), "{restored}");
    let reply = roads.record(&tree, "m3");
    assert_eq!(reply["to"], "roads-east/lead-owl");
    assert_eq!(reply["reply_to"], serde_json::json!([&original]));
    assert_eq!(reply["body"], final_draft);
    assert_eq!(roads.record(&tree, &original)["acked"], false);
    assert_eq!(roads.record(&tree, &newer)["acked"], false);

    screen.keys(&["R"]);
    screen.paste("Keep the west ramp closed");
    screen.wait_for("second complete reply before the uncertain send", |text| {
        reply_rows(text, 60, 24).is_some_and(|(body, draft)| {
            body.first() == Some(&"NEED:   Inspect the bridge")
                && draft.contains(&"Keep the west ramp closed▏")
        })
    });
    screen.keys(&["Enter"]);
    screen.wait_for(
        "uncertain publication closes the draft and restores the detail",
        |text| {
            selected(text).contains("Inspect the bridge")
                && detail_rows(text, "Message").next() == Some("")
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.contains("m4 in roads-east was linked"))
                && !text.contains("── Reply")
        },
    );
    screen.keys(&["Enter"]);
    screen.wait_for(
        "Enter is inert once the uncertain draft has closed",
        |text| {
            selected(text).contains("Inspect the bridge")
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.starts_with("e done"))
        },
    );
    assert_eq!(
        roads.record(&tree, "m4")["body"],
        "Keep the west ramp closed"
    );
    assert_eq!(
        roads.record(&tree, "m4")["reply_to"],
        serde_json::json!([&original])
    );
    assert_eq!(roads.env.row(&tree, "lead")["unacked"], 2);
    assert_eq!(roads.record(&tree, &original)["acked"], false);
    screen.close();
}

#[test]
fn acknowledging_a_scrolled_need_shows_the_next_detail_from_the_top() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let send = |title, at| {
        let body = format!("{title}\n{}", "Check each deck panel\n".repeat(20));
        let id = roads.send(&tree, "lead-owl", "external:owner", &body, &[]);
        roads.set_message_time(&tree, &id, at);
        format!("{tree} {id} · {at}")
    };
    let next = send("Survey the inlet", "2026-01-01T00:00:00Z");
    let current = send("Inspect the deck", "2026-01-02T00:00:00Z");
    let author = format!("From {tree}/lead-owl");

    let screen = Screen::open(&roads.env, &roads.env.cmd(&["status", "-i"]), "60", "24");
    screen.show_needs();
    screen.wait_for("top of the selected deck detail", |text| {
        selected(text).contains("Inspect the deck")
            && detail_rows(text, "Message").next() == Some(current.as_str())
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("e done"))
    });
    screen.keys(&["J"]);
    screen.wait_for("deck detail scrolled past its header", |text| {
        detail_rows(text, "Message").next() == Some(author.as_str())
    });

    screen.keys(&["e"]);
    screen.wait_for(
        "top of the scrollable inlet detail after acknowledging the deck",
        |text| {
            selected(text).contains("Survey the inlet")
                && !needs_rows(text).any(|row| row.contains("Inspect the deck"))
                && detail_rows(text, "Message").next() == Some(next.as_str())
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.starts_with("acknowledged"))
        },
    );
    screen.keys(&["J"]);
    screen.wait_for(
        "inlet detail still scrolls after acknowledging the deck",
        |text| detail_rows(text, "Message").next() == Some(author.as_str()),
    );
    screen.close();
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
            && selected(text).contains("Survey the west pier")
            && detail_rows(text, "Message").any(|row| row == "Survey the west pier")
    });
    assert!(
        moved.find("Inspect the east pier") < moved.find("roads-west · 1"),
        "{moved}"
    );

    // Acknowledge the displayed request while local rereads are gated.
    screen.keys(&["g"]);
    screen.wait(&format!("roads-east {newest}"));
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
    let feedback = format!("acknowledged {east} {newest}");
    let footer_has_feedback = |text: &str| {
        text.lines()
            .last()
            .is_some_and(|row| row.trim_end() == feedback)
    };
    screen.wait_for("acknowledgement survives the stale warning", |text| {
        super::refresh::displayed_age(text).is_some() && footer_has_feedback(text)
    });
    gate.release("after-ack");
    screen.wait_for("acknowledgement survives the fresh read", |text| {
        super::refresh::displayed_age(text).is_none()
            && footer_has_feedback(text)
            && detail_rows(text, "Message").any(|row| row == "Inspect the east pier")
    });
    screen.keys(&["k"]);
    screen.wait_for(
        "next key dismisses acknowledgement and selects the previous need",
        |text| {
            selected(text).contains("Survey the west pier")
                && detail_rows(text, "Message").any(|row| row == "Survey the west pier")
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.starts_with("e done"))
        },
    );
    screen.close();
}

fn marker_number(row: &str) -> Option<usize> {
    row.split_once("Survey marker ")?.1.get(..2)?.parse().ok()
}

fn items(text: &str) -> Vec<usize> {
    needs_rows(text).filter_map(marker_number).collect()
}

fn marker_on_complete_page(text: &str, width: usize, height: usize) -> Option<usize> {
    let border = needs_list_bottom(text, width, height)?;
    if needs_rows(text).filter(|row| row.starts_with('>')).count() != 1 {
        return None;
    }
    let marker = marker_number(selected(text))?;
    let visible = items(text);
    let range = format!(" {}–{} of 40 ", visible.first()? + 1, visible.last()? + 1);
    // A pane capture may have the new selection and rows above the old range.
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
    let screen = Screen::open(&roads.env, &command, "60", "18");
    screen.show_needs();
    let first_message = |text: &str| {
        needs_list_bottom(text, 60, 18).is_some()
            && selected(text).contains(&narrow_word)
            && detail_rows(text, "Message").any(|row| row.starts_with("NEED:   "))
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("e done"))
    };
    let list = screen.wait_for("complete initial message", first_message);
    let rows: Vec<_> = needs_rows(&list).collect();
    assert_eq!(
        rows[1].trim_end(),
        format!(">999+  {narrow_word} next"),
        "{list}"
    );
    assert_eq!(rows[2].trim(), format!("{} …+1", "橋".repeat(23)), "{list}");
    assert_eq!(rows[3].trim(), "999+", "{list}");
    assert!(rows[4].trim().is_empty(), "{list}");
    assert!(rows[5].contains("need: lower case"), "{list}");
    assert!(list.contains("NEED:   "), "{list}");
    screen.keys(&["G"]);
    let last = screen.wait("Review: west deck");
    assert!(selected(&last).contains("Review: west deck"), "{last}");
    screen.keys(&["g"]);
    screen.wait_for("complete initial message after g", first_message);

    screen.keys(&["J"]);
    let detail = screen.wait_for("full message with the last explicit line", |text| {
        detail_rows(text, "Message").any(|row| row == "Tail")
    });
    let lines: Vec<_> = detail_rows(&detail, "Message").collect();
    let wide_line = lines
        .iter()
        .position(|row| *row == "橋".repeat(30))
        .unwrap();
    assert_eq!(
        lines[wide_line - 1..wide_line + 3],
        ["", &"橋".repeat(30), "橋", "Tail"],
        "{detail}"
    );
    assert!(detail.contains("NEED:   "), "{detail}");
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);
    screen.keys(&["y"]);
    screen.wait("clipboard copy requested");
    assert_eq!(screen.call(&["show-buffer"]), body);

    screen.keys(&["R"]);
    screen.wait("── Reply");
    screen.paste(&format!("{wide_word}\n\nDraft"));
    let reply = screen.wait_for("complete Unicode original and multiline draft", |text| {
        reply_rows(text, 60, 18)
            .is_some_and(|(body, draft)| body.contains(&"Tail") && draft.contains(&"Draft▏"))
    });
    let (body_rows, draft_rows) = reply_rows(&reply, 60, 18).unwrap();
    assert!(body_rows[0].starts_with("NEED:   "), "{reply}");
    assert_eq!(
        body_rows[1..5],
        ["", &"橋".repeat(30), "橋", "Tail"],
        "{reply}"
    );
    let draft = draft_rows.iter().position(|row| *row == "Draft▏").unwrap();
    assert_eq!(
        draft_rows[draft - 3..draft],
        [&"橋".repeat(30), "橋", ""],
        "{reply}"
    );
    screen.keys(&["Escape"]);
    screen.wait_for("the same detail scroll after cancelling reply", |text| {
        detail_rows(text, "Message").any(|row| row == "Tail")
    });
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
    let assert_range = |text: &str, width, height, range| {
        assert!(
            needs_list_bottom(text, width, height)
                .unwrap()
                .contains(range),
            "{text}"
        );
    };
    assert_range(&current, 60, 24, "1–4 of 40");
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
    wait_selected(38, 60, 24);
    screen.keys(&["C-d"]);
    wait_selected(39, 60, 24);
    screen.keys(&["k"]);
    wait_selected(38, 60, 24);
    screen.call(&["resize-window", "-x", "60", "-y", "10"]);
    let short = wait_selected(38, 60, 10);
    assert_eq!(items(&short), [38], "{short}");
    screen.keys(&["PageDown"]);
    wait_selected(39, 60, 10);
    screen.call(&["resize-window", "-x", "200", "-y", "60"]);
    let wide = wait_selected(39, 200, 60);
    assert!(
        needs_rows(&wide).any(|row| row.trim() == "roads-south · 10"),
        "{wide}"
    );
    assert_range(&wide, 200, 60, "15–40 of 40");
    screen.wait_for("details for the selected item after resize", |text| {
        marker_on_complete_page(text, 200, 60) == Some(39)
            && detail_rows(text, "Message").any(|row| row == "Survey marker 39")
    });
    screen.keys(&["g"]);
    let top = screen.wait_for(
        "first page and message after returning to the top",
        |text| {
            marker_on_complete_page(text, 200, 60) == Some(0)
                && detail_rows(text, "Message").any(|row| row == "Survey marker 00")
        },
    );
    assert_range(&top, 200, 60, "1–26 of 40");
    screen.close();
}
