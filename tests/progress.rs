//! The single reader shared by inbox and status.
#![cfg(feature = "test-support")]
mod common;
mod team_env;

use serde_json::json;
use team_env::*;

#[test]
fn status_counts_only_unacknowledged_messages_to_each_recipient() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    env.ok(&["create", &format!("{instance}/helper")]);
    env.ok(&["create", &format!("{instance}/scout")]);
    let lead = env.member(&instance, "lead");
    let helper = env.member(&instance, "helper");
    let unread = |role| env.row(&instance, role)["unacked"].as_u64().unwrap();
    assert_eq!(unread("lead"), 0);
    for to in [&lead, &helper, &lead] {
        let out = env.publish(&instance, &json!({"to": to, "body": "hello"}));
        assert!(out.status.success(), "{}", both(&out));
    }
    let ack = |id: &str, record: &str| {
        let start = env.starts(id).last().unwrap().clone();
        let out = env
            .cmd(&["msg", "ack", record])
            .env("BORGCHART_TEAM", &instance)
            .env("BORGCHART_MEMBER", id)
            .env(
                "BORGCHART_INCARNATION",
                start["env"]["BORGCHART_INCARNATION"].as_str().unwrap(),
            )
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", both(&out));
    };
    ack(&lead, "m1");
    assert_eq!(unread("lead"), 1);
    assert_eq!(unread("helper"), 1);
    assert_eq!(unread("scout"), 0);
    ack(&lead, "m3");
    ack(&helper, "m2");
    assert_eq!(unread("lead"), 0);
    assert_eq!(unread("helper"), 0);
    env.ok(&["stop", &instance]);
}
