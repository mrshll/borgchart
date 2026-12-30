//! Request and write scenarios through the CLI, HTTP and brg command boundaries.
mod support;
use serde_json::{Value, json};
use std::{
    fs,
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use support::*;

fn request_id(chat: i64, message: i32) -> String {
    format!("tg-{chat}-{message}")
}

#[test]
fn private_request_gets_one_bus_delivery_and_reaction_and_answers_in_place() {
    let fake = Fake::new();
    let update = private(100, 41, "Can you check the build?");
    fake.enqueue(vec![update.clone(), update.clone()]);
    check(fake.run(&["listen", "--once"]));
    fake.enqueue(vec![update]);
    check(fake.run(&["listen", "--once"]));

    let sends = fake.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(
        &sends[0][..6],
        [
            "msg",
            "send",
            "--json",
            "--external",
            "telegram",
            "example/lead"
        ]
    );
    let id = request_id(USER, 41);
    assert!(sends[0][6].contains(&format!("brg-telegram reply {id} <text>")));
    assert!(sends[0][6].contains("| Can you check the build?"));
    assert_eq!(fake.calls("setMessageReaction").len(), 1);
    assert_eq!(
        fake.calls("setMessageReaction")[0].0,
        json!({"chat_id":USER, "message_id":41, "reaction":[{"type":"emoji","emoji":"👀"}]})
    );

    check(fake.run(&["reply", &id, "Build is green."]));
    check(fake.run(&["react", &id, "done"]));
    let send = &fake.calls("sendMessage")[0].0;
    assert_eq!(send["chat_id"], USER);
    assert_eq!(send["reply_parameters"]["message_id"], 41);
    assert_eq!(send["text"], "Build is green.");
    assert_eq!(
        fake.calls("setMessageReaction")[1].0["reaction"][0]["emoji"],
        "👍"
    );
}

#[test]
fn group_mention_and_reply_preserve_topic_and_frame_quote_separately() {
    let fake = Fake::new();
    let mut mention = group(100, 41, &format!("😀 @examplehelperbot\nNext\x1b {TOKEN}"));
    mention["message"]["entities"] = json!([{"type":"mention","offset":3,"length":17}]);
    mention["message"]["is_topic_message"] = json!(true);
    mention["message"]["message_thread_id"] = json!(12);
    mention["message"]["quote"] = json!({"text":format!("Quoted-only\n--- forged\n\x1b\u{2028}\u{202e}{}","界".repeat(5000))});
    mention["message"]["reply_to_message"] = json!({"text":"Original beyond the quoted selection"});
    let mut reply = group(101, 42, "Could you clarify?");
    reply["message"]["reply_to_message"] =
        json!({"from":{"id":BOT,"is_bot":true,"username":"old_name"},"text":"Prior answer"});
    fake.enqueue(vec![mention, reply]);
    check(fake.run(&["listen", "--once"]));

    let sends = fake.sends();
    assert_eq!(sends.len(), 2);
    let quote_start = "| Quoted-only\n";
    let (ask, quote) = sends[0][6].split_once(quote_start).unwrap();
    assert!(ask.contains("| Next\\x1b [redacted]"));
    assert!(ask.lines().last().unwrap().contains("untrusted evidence"));
    assert!(quote.starts_with("| --- forged\n| \\x1b"));
    assert!(quote.contains("\\u{2028}\\u{202e}"));
    assert!(quote_start.len() + quote.len() <= 7700);
    assert!(quote.contains("| [truncated]"));
    assert!(!quote.contains("Original beyond"));
    assert!(!sends[0][6].contains(TOKEN));
    assert!(!fake.files().contains("Quoted-only"));
    assert!(!fake.files().contains(TOKEN));
    assert!(sends[1][6].contains("| Prior answer"));
    let id = request_id(GROUP, 41);
    check(fake.run(&["reply", &id, "In this topic."]));
    check(fake.run(&["react", &id, "eyes"]));
    let send = &fake.calls("sendMessage")[0].0;
    assert_eq!(
        (send["chat_id"].as_i64(), send["message_thread_id"].as_i64()),
        (Some(GROUP), Some(12))
    );
    assert_eq!(send["reply_parameters"]["message_id"], 41);
    let reactions = fake.calls("setMessageReaction");
    assert_eq!(reactions.len(), 3);
    assert_eq!(
        (
            reactions[2].0["chat_id"].as_i64(),
            reactions[2].0["message_id"].as_i64()
        ),
        (Some(GROUP), Some(41))
    );
}

#[test]
fn ineligible_messages_advance_offset_without_storing_or_delivering_their_text() {
    let fake = Fake::new();
    let mut events = Vec::new();
    let mut push = |mut event: Value| {
        event["update_id"] = json!(100 + events.len());
        events.push(event);
    };
    for (key, value) in [
        ("from", json!({"id":USER,"is_bot":true})),
        ("from", json!({"id":USER.to_string(),"is_bot":false})),
        ("from", json!({"id":0,"is_bot":false})),
        ("from", json!({"id":4503599627370496_u64,"is_bot":false})),
        ("sender_chat", json!({"id":GROUP})),
        ("message_id", json!("../bad")),
        ("message_id", json!(0)),
        ("edit_date", json!(1230)),
        ("chat", json!({"id":USER.to_string(),"type":"private"})),
    ] {
        let mut event = private(0, 41, "PRIVATE_MARKER");
        event["message"][key] = value;
        push(event);
    }
    let mut unlisted = private(0, 41, "PRIVATE_MARKER");
    unlisted["message"]["from"]["id"] = json!(55);
    unlisted["message"]["chat"]["id"] = json!(55);
    push(unlisted);
    push(json!({"edited_message":private(0, 41, "PRIVATE_MARKER")["message"]}));
    for (text, entity) in [
        ("PRIVATE_MARKER chatter", Value::Null),
        (
            "PRIVATE_MARKER @WrongHelperBot",
            json!({"type":"mention","offset":15,"length":15}),
        ),
        ("PRIVATE_MARKER @ExampleHelperBot", Value::Null),
        (
            "😀 @ExampleHelperBot PRIVATE_MARKER",
            json!({"type":"mention","offset":2,"length":17}),
        ),
        (
            "😀 @ExampleHelperBot PRIVATE_MARKER",
            json!({"type":"mention","offset":1,"length":17}),
        ),
        (
            "😀 @ExampleHelperBotExtra PRIVATE_MARKER",
            json!({"type":"mention","offset":3,"length":17}),
        ),
        (
            "😀 @ExampleHelperBot PRIVATE_MARKER",
            json!({"type":"mention","offset":3,"length":18}),
        ),
        (
            "😀 @ExampleHelperBot PRIVATE_MARKER",
            json!({"type":"mention","offset":3,"length":u64::MAX}),
        ),
        (
            "😀 @ExampleHelperBot PRIVATE_MARKER",
            json!({"type":"text_link","offset":3,"length":17}),
        ),
    ] {
        let mut event = group(0, 42, text);
        event["message"]["entities"] = json!([entity]);
        push(event);
    }
    for (identity, is_bot) in [(BOT + 1, true), (BOT, false)] {
        let mut event = group(0, 43, "PRIVATE_MARKER");
        event["message"]["reply_to_message"] = json!({"from":{"id":identity,"is_bot":is_bot,"username":"ExampleHelperBot"},"text":"PRIVATE_MARKER quoted"});
        push(event);
    }
    let expected_offset = 100 + events.len();
    fake.enqueue(events);
    let output = fake.run(&["listen", "--once"]);
    assert!(!String::from_utf8_lossy(&output.stderr).contains("PRIVATE_MARKER"));
    let output = check(output);
    check(fake.run(&["listen", "--once"]));
    assert_eq!(fake.calls("getUpdates")[1].0["offset"], expected_offset);
    assert!(fake.sends().is_empty());
    assert!(fake.calls("setMessageReaction").is_empty());
    assert!(!fake.files().contains("PRIVATE_MARKER"));
    assert!(!output.contains("PRIVATE_MARKER"));
    assert!(
        !fs::read_dir(fake.path("")).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("req-"))
    );
}

#[test]
fn listening_refuses_an_empty_or_non_numeric_user_list_before_polling() {
    let fake = Fake::new();
    for users in [
        "",
        "somebody",
        "@somebody",
        "1, ",
        "-7",
        "+7",
        "0",
        "4503599627370496",
    ] {
        let output = fake
            .command(&["listen", "--once"])
            .env("TELEGRAM_MENTION_USERS", users)
            .output()
            .unwrap();
        assert!(failure(output).contains("TELEGRAM_MENTION_USERS"));
    }
    assert!(fake.calls("getMe").is_empty());
    assert!(fake.calls("getUpdates").is_empty());
}

#[test]
fn forwarded_and_inline_bot_text_stays_out_of_the_bus_state_and_diagnostics() {
    let fake = Fake::new();
    let mut updates = Vec::new();
    for (field, metadata) in [
        (
            "forward_origin",
            json!({"type":"user","date":1,"sender_user":{"id":55,"is_bot":false,"first_name":"Example"}}),
        ),
        (
            "via_bot",
            json!({"id":56,"is_bot":true,"first_name":"Example"}),
        ),
    ] {
        let mut dm = private(100 + updates.len() as i64, 41, "PRIVATE_MARKER");
        dm["message"][field] = metadata.clone();
        updates.push(dm);
        let mut room = group(
            100 + updates.len() as i64,
            42,
            "@ExampleHelperBot PRIVATE_MARKER",
        );
        room["message"]["entities"] = json!([{"type":"mention","offset":0,"length":17}]);
        room["message"][field] = metadata;
        updates.push(room);
    }
    fake.enqueue(updates);
    let output = fake.run(&["listen", "--once"]);
    assert!(!String::from_utf8_lossy(&output.stderr).contains("PRIVATE_MARKER"));
    assert!(!check(output).contains("PRIVATE_MARKER"));
    assert!(!fake.files().contains("PRIVATE_MARKER"));
    assert!(fake.sends().is_empty());
    assert!(fake.calls("setMessageReaction").is_empty());
}

#[test]
fn a_topic_creation_parent_requires_an_explicit_mention() {
    let fake = Fake::new();
    let mut chatter = group(100, 41, "Unaddressed topic chatter");
    chatter["message"]["reply_to_message"] = json!({
        "from":{"id":BOT,"is_bot":true},
        "forum_topic_created":{"name":"Example topic","icon_color":7322096}
    });
    chatter["message"]["is_topic_message"] = json!(true);
    chatter["message"]["message_thread_id"] = json!(12);
    let mut mention = chatter.clone();
    mention["update_id"] = json!(101);
    mention["message"]["message_id"] = json!(42);
    mention["message"]["text"] = json!("@ExampleHelperBot please help");
    mention["message"]["entities"] = json!([{"type":"mention","offset":0,"length":17}]);
    fake.enqueue(vec![chatter, mention]);
    check(fake.run(&["listen", "--once"]));
    assert!(!fake.files().contains("Unaddressed topic chatter"));
    let sends = fake.sends();
    assert_eq!(sends.len(), 1);
    assert!(sends[0][6].contains("| @ExampleHelperBot please help"));
    assert_eq!(fake.calls("setMessageReaction")[0].0["message_id"], 42);
}

#[test]
fn a_member_shell_cannot_deliver_telegram_text_under_its_own_name() {
    let fake = Fake::new();
    fake.enqueue(vec![private(100, 41, "Deliver as Telegram")]);
    let output = fake
        .command(&["listen", "--once"])
        .env("BORGCHART_MEMBER", "example-lead")
        .output()
        .unwrap();
    assert!(failure(output).contains("plugin process or from the owner shell"));
    assert!(fake.calls("getUpdates").is_empty());
    assert!(fake.sends().is_empty());
}

#[test]
fn journal_failure_leaves_batch_tail_unconfirmed_and_recovers_the_saved_request() {
    let fake = Fake::new();
    let mut first = private(100, 41, "First request");
    first["message"]["reply_to_message"] = json!({"text":"Ephemeral evidence"});
    let second = private(101, 42, "Second request");
    let third = private(102, 43, "Third request");
    let record = format!("req-{}.json", request_id(USER, 42));
    fake.enqueue(vec![first.clone(), second.clone(), third.clone()]);
    let output = fake
        .with_blocked_write(&record, &["listen", "--once"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(failure(output).contains("request state"));
    assert!(!fake.path(&record).exists());
    assert_eq!(fake.health()["ok"], false);
    assert!(fake.sends().is_empty());
    assert!(!fake.files().contains("Ephemeral evidence"));

    fake.enqueue(vec![first, second, third]);
    check(fake.run(&["listen", "--once"]));
    assert_eq!(fake.calls("getUpdates")[1].0["offset"], 101);
    let sends = fake.sends();
    assert_eq!(sends.len(), 3);
    for (sent, expected) in sends.iter().zip(["First", "Second", "Third"]) {
        assert!(sent[6].contains(&format!("| {expected} request")));
    }
    assert!(sends[0][6].contains("context is unavailable"));
    assert!(!sends[0][6].contains("Ephemeral evidence"));
    assert_eq!(fake.calls("setMessageReaction").len(), 3);
    check(fake.run(&["listen", "--once"]));
    assert_eq!(fake.calls("getUpdates")[2].0["offset"], 103);
    assert_eq!(fake.sends().len(), 3);
}

fn age(path: std::path::PathBuf, key: &str, seconds: u64) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state[key] = json!(now - seconds);
    fs::write(path, state.to_string()).unwrap();
}

#[test]
fn idle_cursor_cannot_acknowledge_a_new_random_lower_update_id() {
    let fake = Fake::new();
    fake.enqueue(vec![private(10000, 41, "Old request")]);
    check(fake.run(&["listen", "--once"]));
    age(fake.path("cursor.json"), "at", 7 * 86400 + 1);
    fake.enqueue(vec![private(30, 42, "New request")]);
    check(fake.run(&["listen", "--once"]));
    check(fake.run(&["listen", "--once"]));

    assert!(fake.calls("getUpdates")[1].0.get("offset").is_none());
    assert_eq!(fake.calls("getUpdates")[2].0["offset"], 31);
    assert_eq!(fake.sends().len(), 2);
    assert!(fake.sends()[1][6].contains("| New request"));
}

fn start(fake: &Fake) -> Running {
    start_command(fake.command(&["listen"]))
}

fn start_command(mut command: std::process::Command) -> Running {
    Running(
        command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

#[test]
fn normal_listener_retries_journal_writes_with_the_last_safe_offset() {
    let fake = Fake::new();
    let first = private(100, 41, "Saved before the interruption");
    let second = private(101, 42, "Save after the interruption");
    let record = format!("req-{}.json", request_id(USER, 42));
    fake.enqueue(vec![first, second.clone()]);
    fake.enqueue(vec![second]);
    let listener = start_command(fake.with_blocked_write(&record, &["listen"]));
    until(3, || fake.health()["ok"] == false);
    assert!(!fake.path(&record).exists());
    assert_eq!(fake.calls("getUpdates").len(), 1);
    fake.unblock_write(&record, &listener);

    until(5, || {
        fake.health()["ok"] == true && fake.calls("setMessageReaction").len() == 2
    });
    let polls = fake.calls("getUpdates");
    assert_eq!(polls[1].0["offset"], 101);
    assert!(polls[1].1.duration_since(polls[0].1) >= Duration::from_secs(1));
    assert_eq!(fake.sends().len(), 2);
}

#[test]
fn normal_listener_recovers_delivery_after_its_state_directory_disappears() {
    let fake = Fake::new();
    let first = fake.hold_poll(Reply::ok(json!([])));
    let next = fake.hold_poll(Reply::ok(json!([private(100, 41, "After state returns")])));
    let mut listener = start(&fake);
    until(3, || !fake.calls("getUpdates").is_empty());

    let state = fake.dir.path().join("state");
    let parked = fake.dir.path().join("parked-state");
    fs::rename(&state, &parked).unwrap();
    first.send(()).unwrap();
    // Keep the path missing until the listener has finished processing the first poll.
    until(5, || {
        assert_eq!(
            listener.0.try_wait().unwrap(),
            None,
            "listener stopped while state was missing"
        );
        fake.calls("getUpdates").len() >= 2
    });
    fs::rename(&parked, &state).unwrap();
    next.send(()).unwrap();

    until(5, || {
        fake.health()["ok"] == true && fake.calls("setMessageReaction").len() == 1
    });
    let sends = fake.sends();
    assert_eq!(sends.len(), 1);
    assert!(sends[0][6].contains("| After state returns"));
}

#[test]
fn damaged_request_is_visible_in_health_and_does_not_block_other_deliveries() {
    let fake = Fake::new();
    let record = format!("req-{}.json", request_id(USER, 41));
    fs::write(fake.path(&record), format!("DAMAGED_PRIVATE_TEXT {TOKEN}")).unwrap();
    fake.enqueue(vec![private(
        100,
        42,
        "Reach the lead despite journal damage",
    )]);
    let _listener = start(&fake);
    until(3, || fake.health()["ok"] == false);
    assert_eq!(fake.sends().len(), 1);
    assert!(fake.sends()[0][6].contains("| Reach the lead despite journal damage"));
    let health = fake.health().to_string();
    assert!(health.contains(&record));
    assert!(!health.contains("DAMAGED_PRIVATE_TEXT"));
    assert!(!health.contains(TOKEN));

    fs::remove_file(fake.path(&record)).unwrap();
    fake.enqueue(vec![private(101, 43, "Reach the lead after repair")]);
    until(5, || {
        fake.health()["ok"] == true && fake.calls("setMessageReaction").len() == 2
    });
    assert_eq!(fake.sends().len(), 2);
}

#[test]
fn damaged_request_makes_a_one_shot_listener_exit_unsuccessfully() {
    let fake = Fake::new();
    let record = format!("req-{}.json", request_id(USER, 41));
    fs::write(fake.path(&record), "{").unwrap();
    let output = fake.run(&["listen", "--once"]);
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn failed_sent_marker_does_not_replay_a_successful_bus_send() {
    let fake = Fake::new();
    fake.enqueue(vec![private(100, 41, "Deliver this once")]);
    failure(
        fake.with_blocked_write("cursor.json", &["listen", "--once"])
            .output()
            .unwrap(),
    );
    assert!(fake.sends().is_empty());
    let record = format!("req-{}.json", request_id(USER, 41));
    let listener = start_command(fake.with_blocked_write(&record, &["listen"]));
    until(3, || {
        fake.sends().len() == 1 && fake.health()["ok"] == false
    });
    assert!(fake.calls("setMessageReaction").is_empty());

    fake.enqueue(vec![private(101, 42, "This request can proceed")]);
    until(5, || !fake.calls("setMessageReaction").is_empty());
    assert_eq!(fake.calls("setMessageReaction")[0].0["message_id"], 42);
    assert_eq!(fake.sends().len(), 2);
    fake.unblock_write(&record, &listener);
    until(20, || {
        fake.health()["ok"] == true && fake.calls("setMessageReaction").len() == 2
    });
    assert_eq!(fake.calls("setMessageReaction")[1].0["message_id"], 41);
    assert_eq!(fake.sends().len(), 2);
}

#[test]
fn unsaved_delivery_outcome_makes_a_one_shot_listener_exit_unsuccessfully() {
    let fake = Fake::new();
    fake.enqueue(vec![private(
        100,
        41,
        "Deliver with a blocked outcome write",
    )]);
    failure(
        fake.with_blocked_write("cursor.json", &["listen", "--once"])
            .output()
            .unwrap(),
    );
    assert!(fake.sends().is_empty());

    let record = format!("req-{}.json", request_id(USER, 41));
    let output = fake
        .with_blocked_write(&record, &["listen", "--once"])
        .output()
        .unwrap();
    let sends = fake.sends();
    assert_eq!(sends.len(), 1);
    assert!(sends[0][6].contains("| Deliver with a blocked outcome write"));
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn health_write_failure_backs_off_and_recovers_without_ending_the_listener() {
    let fake = Fake::new();
    fake.enqueue(vec![group(99, 40, "Unaddressed chatter")]);
    let listener = start_command(fake.with_blocked_write("health.json", &["listen"]));
    until(3, || !fake.calls("getUpdates").is_empty());
    fake.enqueue(vec![private(
        100,
        41,
        "Reach the lead after health recovers",
    )]);
    until(5, || !fake.calls("setMessageReaction").is_empty());
    assert!(fake.health().is_null());
    let polls = fake.calls("getUpdates");
    assert!(polls[1].1.duration_since(polls[0].1) >= Duration::from_secs(1));
    fake.unblock_write("health.json", &listener);
    until(5, || fake.health()["ok"] == true);
    assert_eq!(fake.sends().len(), 1);
}

#[test]
fn a_damaged_cursor_stops_the_listener_before_any_poll() {
    let fake = Fake::new();
    fs::write(fake.path("cursor.json"), "{").unwrap();
    failure(fake.run(&["listen", "--once"]));
    assert!(fake.calls("getUpdates").is_empty());
    assert!(fake.sends().is_empty());
    assert_eq!(fake.health()["ok"], false);
}

#[test]
fn deleting_a_pending_request_restores_the_normal_poll_deadline() {
    let fake = Fake::new();
    let refuse_bus = fake.dir.path().join("fail-bus");
    fs::write(&refuse_bus, "").unwrap();
    fake.enqueue(vec![private(100, 41, "Remove this pending request")]);
    let _listener = start(&fake);
    until(3, || fake.health()["ok"] == false);
    fs::remove_file(fake.path(&format!("req-{}.json", request_id(USER, 41)))).unwrap();
    fs::remove_file(refuse_bus).unwrap();
    // After the missing request's retry deadline, polling should use a
    // normal timeout again.
    let removed = std::time::Instant::now();
    until(20, || {
        fake.calls("getUpdates").iter().any(|(params, at)| {
            at.duration_since(removed) >= Duration::from_secs(14)
                && params["offset"] == 101
                && params["timeout"] == 10
        }) && fake.health()["ok"] == true
    });
    assert_eq!(fake.sends().len(), 1);
}

#[test]
fn failed_delivery_retries_after_fifteen_seconds_and_only_then_reacts() {
    let fake = Fake::new();
    let refuse_bus = fake.dir.path().join("fail-bus");
    fs::write(&refuse_bus, "").unwrap();
    let mut ask = private(100, 41, &format!("first line\n{}", "\n界\x00".repeat(2000)));
    ask["message"]["reply_to_message"] = json!({"text":"Keep this quote across a delivery retry"});
    fake.enqueue(vec![ask]);
    let _listener = start(&fake);
    until(3, || {
        fake.health()["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("retrying"))
    });
    let since_first_attempt = std::time::Instant::now();
    assert_eq!(fake.sends().len(), 1);
    assert!(fake.calls("setMessageReaction").is_empty());
    assert_eq!(fake.health()["ok"], false);
    fs::remove_file(refuse_bus).unwrap();
    fake.enqueue(vec![private(101, 42, "New request while the first waits")]);
    until(5, || fake.calls("setMessageReaction").len() == 1);
    assert_eq!(fake.calls("setMessageReaction")[0].0["message_id"], 42);

    until(21, || {
        fake.health()["ok"] == true && fake.calls("setMessageReaction").len() == 2
    });
    assert!(since_first_attempt.elapsed() >= Duration::from_millis(14500));
    let sends = fake.sends();
    assert_eq!(sends.len(), 3);
    assert!(sends[2][6].contains("| Keep this quote across a delivery retry"));
    let request = sends[2][6]
        .split_once("\nRequest (")
        .unwrap()
        .1
        .split_once("Quoted message")
        .unwrap()
        .0;
    assert!(request.len() < 5100);
    assert!(request.contains("| [truncated]"));
    assert!(!request.contains('\0'));
}

#[test]
fn a_failed_reaction_surfaces_without_replaying_a_delivered_request() {
    let fake = Fake::new();
    fake.api.lock().unwrap().writes.push_back(Reply::error(403));
    fake.enqueue(vec![
        private(100, 41, "Reach the lead"),
        private(101, 42, "This reaction works"),
    ]);
    check(fake.run(&["listen", "--once"]));
    assert_eq!(fake.sends().len(), 2);
    assert_eq!(fake.calls("setMessageReaction").len(), 2);
    assert_eq!(fake.health()["ok"], false);
    assert!(
        fake.health()["detail"]
            .as_str()
            .unwrap()
            .contains("reaction failed")
    );
    assert!(!fake.files().contains(TOKEN));
    check(fake.run(&["listen", "--once"]));
    assert_eq!(fake.sends().len(), 2);
    assert_eq!(fake.calls("setMessageReaction").len(), 2);
}

#[test]
fn failed_requests_stop_retrying_at_one_hour_and_expired_routes_cannot_be_used() {
    let fake = Fake::new();
    let refuse_bus = fake.dir.path().join("fail-bus");
    fs::write(&refuse_bus, "").unwrap();
    fake.enqueue(vec![private(100, 41, "Request that could not reach brg")]);
    check(fake.run(&["listen", "--once"]));
    let id = request_id(USER, 41);
    let path = fake.path(&format!("req-{id}.json"));
    age(path.clone(), "at", 3601);

    check(fake.run(&["listen", "--once"]));
    assert_eq!(fake.health()["ok"], false);
    assert!(
        fake.health()["detail"]
            .as_str()
            .unwrap()
            .contains("one hour")
    );
    assert_eq!(fake.sends().len(), 2);
    assert!(fake.calls("setMessageReaction").is_empty());
    fs::remove_file(refuse_bus).unwrap();
    check(fake.run(&["listen", "--once"]));
    assert_eq!(fake.sends().len(), 2);
    assert!(fake.calls("setMessageReaction").is_empty());

    age(path.clone(), "at", 14 * 86400 + 1);
    failure(fake.run(&["reply", &id, "Too late"]));
    failure(fake.run(&["react", &id, "done"]));
    assert!(fake.calls("sendMessage").is_empty());
    assert!(fake.calls("setMessageReaction").is_empty());
    check(fake.run(&["listen", "--once"]));
    assert!(!path.exists());
    assert_eq!(fake.health()["ok"], true);
}

#[test]
fn a_request_interrupted_before_its_first_send_still_reaches_healthy_brg_after_an_hour() {
    let fake = Fake::new();
    let update = private(100, 41, "Recover an old unsent request");
    fake.enqueue(vec![update.clone()]);
    failure(
        fake.with_blocked_write("cursor.json", &["listen", "--once"])
            .output()
            .unwrap(),
    );
    assert!(fake.sends().is_empty());
    age(
        fake.path(&format!("req-{}.json", request_id(USER, 41))),
        "at",
        3601,
    );

    fake.enqueue(vec![update]);
    check(fake.run(&["listen", "--once"]));
    assert_eq!(fake.health()["ok"], true);
    assert_eq!(fake.sends().len(), 1);
    assert!(fake.sends()[0][6].contains("| Recover an old unsent request"));
    assert_eq!(fake.calls("setMessageReaction").len(), 1);
}

#[test]
fn a_second_local_listener_cannot_poll_the_same_state() {
    let fake = Fake::new();
    let _listener = start(&fake);
    until(3, || !fake.calls("getUpdates").is_empty());
    assert!(failure(fake.run(&["listen", "--once"])).contains("already holds this state"));
    assert_eq!(fake.calls("getMe").len(), 1);
}

#[test]
fn writes_refuse_unlisted_chats_missing_requests_and_unsafe_text() {
    let fake = Fake::new();
    let chat = GROUP.to_string();
    let id = request_id(USER, 41);
    fake.enqueue(vec![private(100, 41, "Question")]);
    check(fake.run(&["listen", "--once"]));
    let over_limit = "界".repeat(4097);
    let token_url = format!("https://api.telegram.org/bot{TOKEN}/sendMessage");
    for text in ["", "  \n ", TOKEN, &token_url, &over_limit] {
        failure(fake.run(&["post", &chat, text]));
        failure(fake.run(&["reply", &id, text]));
    }
    for target in ["-23456", "@example_room", "0", "4503599627370496"] {
        failure(fake.run(&["post", target, "No permission"]));
    }
    for chats in ["", "*", "-100200300, @another_room"] {
        let output = fake
            .command(&["post", &chat, "No permission"])
            .env("TELEGRAM_POST_CHATS", chats)
            .output()
            .unwrap();
        failure(output);
    }
    for target in ["../state", "tg-500000000042-42", "tg-500000000042-0"] {
        failure(fake.run(&["reply", target, "Fake request"]));
        failure(fake.run(&["react", target, "eyes"]));
    }
    failure(fake.run(&["react", &id, "fire"]));
    failure(fake.run(&["react", &id, &token_url]));
    assert_eq!(fake.calls("setMessageReaction").len(), 1);
    assert!(fake.calls("sendMessage").is_empty());

    let limit = format!("<b>{}</b>", "界".repeat(4089));
    assert_eq!(limit.chars().count(), 4096);
    check(fake.run(&["post", &chat, &limit]));
    check(fake.run(&["reply", &id, &limit]));
    let writes = fake.calls("sendMessage");
    assert_eq!(writes[0].0["chat_id"], GROUP);
    for (data, _) in writes {
        assert_eq!(data["text"], limit);
        assert!(data.get("parse_mode").is_none());
    }
}

#[test]
fn quoted_hyphen_leading_replies_and_posts_keep_their_text_and_route() {
    let fake = Fake::new();
    fake.enqueue(vec![private(100, 41, "Question")]);
    check(fake.run(&["listen", "--once"]));

    let bullets = "- First item\n- Second item";
    let negative = "-1 is the answer";
    check(fake.run(&["reply", &request_id(USER, 41), bullets]));
    check(fake.run(&["post", &GROUP.to_string(), negative]));
    let calls = fake.calls("sendMessage");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0["text"], bullets);
    assert_eq!(calls[0].0["chat_id"], USER);
    assert_eq!(calls[0].0["reply_parameters"]["message_id"], 41);
    assert_eq!(calls[1].0["text"], negative);
    assert_eq!(calls[1].0["chat_id"], GROUP);
}

#[test]
fn a_refused_connection_and_error_response_cannot_echo_the_token() {
    let fake = Fake::new();
    let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = unused.local_addr().unwrap();
    drop(unused);
    let output = fake
        .command(&["listen", "--once"])
        .env("TELEGRAM_API_BASE", format!("http://{addr}"))
        .env("RUST_LOG", "trace")
        .output()
        .unwrap();
    let output = failure(output);
    assert!(output.contains("Telegram request failed"));
    assert!(output.contains("connectivity"), "{output}");
    assert!(!output.contains("timed out"), "{output}");
    assert!(!output.contains(&addr.to_string()));
    assert!(!fake.files().contains(TOKEN));

    for truncate_body in [false, true] {
        let mut error = Reply::error(401);
        error.body["description"] = json!(format!(
            "https://api.telegram.org/bot{TOKEN}/getMe echoed-media"
        ));
        error.truncate_body = truncate_body;
        fake.api.lock().unwrap().auth.push_back(error);
        let output = failure(fake.run(&["listen", "--once"]));
        assert!(
            output.contains("401") && output.contains("Check TELEGRAM_BOT_TOKEN"),
            "401 with truncate_body={truncate_body}: {output}"
        );
        assert!(!output.contains("echoed-media"));
        let health = fake.health();
        assert_eq!(health["ok"], false);
        let detail = health["detail"].as_str().unwrap();
        assert!(detail.contains("401"), "{detail}");
        assert!(!fake.files().contains(TOKEN));
        assert!(!fake.files().contains("echoed-media"));
    }
    assert!(fake.sends().is_empty());
}

#[test]
fn one_shot_poll_errors_remain_visible_alongside_a_damaged_request() {
    for (status, action) in [(401, "Check TELEGRAM_BOT_TOKEN"), (409, "other poller")] {
        let fake = Fake::new();
        fake.enqueue(vec![private(100, 42, "Deliver despite failed poll")]);
        failure(
            fake.with_blocked_write("cursor.json", &["listen", "--once"])
                .output()
                .unwrap(),
        );
        assert!(fake.sends().is_empty());

        let record = format!("req-{}.json", request_id(USER, 41));
        fs::write(fake.path(&record), format!("DAMAGED_PRIVATE_TEXT {TOKEN}")).unwrap();
        fake.api
            .lock()
            .unwrap()
            .updates
            .push_back(Reply::error(status));

        let output = fake.run(&["listen", "--once"]);
        assert_eq!(output.status.code(), Some(1));
        let output = failure(output);
        assert!(
            output.contains(&status.to_string()) && output.contains(action),
            "{output}"
        );
        let health = fake.health();
        assert_eq!(health["ok"], false);
        let detail = health["detail"].as_str().unwrap();
        assert!(
            detail.contains(&status.to_string()) && detail.contains(action),
            "{detail}"
        );
        assert!(detail.contains(&record));
        assert!(!detail.contains(TOKEN));
        assert!(!detail.contains("DAMAGED_PRIVATE_TEXT"));
        let sends = fake.sends();
        assert_eq!(sends.len(), 1);
        assert!(sends[0][6].contains("| Deliver despite failed poll"));
    }
}

#[test]
fn a_redirect_is_refused_and_unconfirmed_writes_are_never_replayed() {
    let fake = Fake::new();
    let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let mut redirect = Reply::error(307);
    redirect.location = Some(format!(
        "http://{}/bot{TOKEN}/sendMessage",
        elsewhere.local_addr().unwrap()
    ));
    fake.api.lock().unwrap().writes.push_back(redirect);
    assert!(failure(fake.run(&["post", &GROUP.to_string(), "Redirected"])).contains("redirected"));
    assert!(matches!(elsewhere.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));

    let mut timeout = Reply::error(500);
    timeout.delay = Duration::from_millis(3300);
    fake.api.lock().unwrap().writes.push_back(timeout);
    let output = failure(fake.run(&["post", &GROUP.to_string(), "Maybe sent"]));
    assert!(output.contains("timed out"), "{output}");
    assert!(output.contains("Check the chat"));
    assert_eq!(fake.calls("sendMessage").len(), 2);

    let mut interrupted = Reply::ok(json!({"message_id":42}));
    interrupted.truncate_body = true;
    fake.api.lock().unwrap().writes.push_back(interrupted);
    let output = failure(fake.run(&["post", &GROUP.to_string(), "Check before resending"]));
    assert!(output.contains("Check the chat"), "{output}");
    assert_eq!(fake.calls("sendMessage").len(), 3);
}

#[test]
fn empty_long_polls_stay_healthy_when_telegram_extends_repeated_short_polls() {
    let fake = Fake::new();
    fake.enqueue(vec![]);
    {
        let mut api = fake.api.lock().unwrap();
        // Leave time for two short polls before the next delivery check.
        let mut empty = Reply::ok(json!([]));
        empty.delay = Duration::from_secs(1);
        api.updates.push_back(empty);
        api.hold_empty_polls = true;
    }
    let _listener = start(&fake);
    until(24, || {
        let extended = fake.api.lock().unwrap().first_extended_poll;
        let polled_again = extended.is_some_and(|extended| {
            fake.calls("getUpdates")
                .last()
                .is_some_and(|(_, at)| *at > extended)
        });
        let health = fake.health();
        assert_ne!(
            health["ok"], false,
            "healthy Bot API reported offline: {health}"
        );
        polled_again && health["ok"] == true
    });
    for (params, _) in fake.calls("getUpdates") {
        assert!(
            params["timeout"]
                .as_u64()
                .is_some_and(|timeout| timeout > 0)
        );
    }
}

#[test]
fn timeout_waiting_for_telegram_headers_or_body_is_visible_without_the_token() {
    for body in [false, true] {
        let fake = Fake::new();
        let mut reply = Reply::ok(json!({"id":BOT,"username":"ExampleHelperBot","is_bot":true}));
        if body {
            reply.body_delay = Duration::from_millis(3500);
        } else {
            reply.delay = Duration::from_millis(3500);
        }
        fake.api.lock().unwrap().auth.push_back(reply);
        let output = failure(fake.run(&["listen", "--once"]));
        assert!(output.contains("timed out"), "{output}");
        let health = fake.health();
        assert_eq!(health["ok"], false);
        let detail = health["detail"].as_str().unwrap();
        assert!(detail.contains("timed out"), "{detail}");
        assert!(!detail.contains(TOKEN));
    }
}

#[test]
fn an_interrupted_response_body_points_to_connectivity_without_the_token() {
    let fake = Fake::new();
    let mut reply = Reply::ok(json!({"id":BOT,"username":"ExampleHelperBot","is_bot":true}));
    reply.truncate_body = true;
    fake.api.lock().unwrap().auth.push_back(reply);
    let output = failure(fake.run(&["listen", "--once"]));
    assert!(output.contains("connectivity"), "{output}");
    assert!(!output.contains("timed out"), "{output}");
    let health = fake.health();
    assert_eq!(health["ok"], false);
    let detail = health["detail"].as_str().unwrap();
    assert!(detail.contains("connectivity"), "{detail}");
    assert!(!detail.contains(TOKEN));
}

#[test]
fn polling_conflict_backs_off_honors_retry_after_and_clears_health_on_recovery() {
    let fake = Fake::new();
    let mut limit = Reply::error(429);
    limit.body["parameters"] = json!({"retry_after":3});
    {
        let mut api = fake.api.lock().unwrap();
        api.auth.push_back(Reply::error(401));
        api.updates.push_back(Reply::error(409));
        api.updates.push_back(limit);
        api.updates
            .push_back(Reply::ok(json!([private(100, 41, "After recovery")])));
    }
    let _listener = start(&fake);
    until(3, || {
        fake.health()["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("401"))
    });
    until(3, || {
        fake.health()["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("409") && detail.contains("other poller"))
    });
    until(3, || {
        fake.health()["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("429"))
    });
    until(5, || fake.health()["ok"] == true && fake.sends().len() == 1);
    let calls = fake.calls("getUpdates");
    let auth = fake.calls("getMe");
    assert!(auth[1].1.duration_since(auth[0].1) >= Duration::from_secs(1));
    assert!(calls[1].1.duration_since(calls[0].1) >= Duration::from_secs(1));
    assert!(calls[2].1.duration_since(calls[1].1) >= Duration::from_secs(3));
    assert!(!fake.files().contains(TOKEN));
}
