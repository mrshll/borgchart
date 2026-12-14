//! Verify the confirmed PR is the only open PR the stack merge can include.

use std::collections::HashSet;

use serde_json::Value;

use super::{Target, valid_id};

const INCOMPLETE: &str = "Cannot verify PR stack. Check it on GitHub";

pub(super) fn verify(pr: &Value, target: &Target) -> Result<(), &'static str> {
    let stack = pr.get("stack").ok_or(INCOMPLETE)?;
    let entry = pr.get("stackEntry").ok_or(INCOMPLETE)?;
    if stack.is_null() && entry.is_null() {
        return Ok(());
    }

    let size = stack["size"].as_u64().ok_or(INCOMPLETE)?;
    let position = entry["position"].as_u64().ok_or(INCOMPLETE)?;
    let entries = &stack["entries"];
    let nodes = entries["nodes"].as_array().ok_or(INCOMPLETE)?;
    if !(1..=size).contains(&position)
        || entries["pageInfo"]["hasNextPage"].as_bool() != Some(false)
        || entries["pageInfo"]["hasPreviousPage"].as_bool() != Some(false)
        || size != nodes.len() as u64
        || size > 100
    {
        return Err(INCOMPLETE);
    }

    let mut positions = HashSet::new();
    let mut ids = HashSet::new();
    let mut numbers = HashSet::new();
    let mut open_below = false;
    for node in nodes {
        let index = node["position"].as_u64().ok_or(INCOMPLETE)?;
        let pull = &node["pullRequest"];
        let id = pull["id"]
            .as_str()
            .filter(|id| valid_id(id))
            .ok_or(INCOMPLETE)?;
        let number = pull["number"].as_u64().ok_or(INCOMPLETE)?;
        let state = pull["state"].as_str().ok_or(INCOMPLETE)?;
        if !(1..=size).contains(&index)
            || !positions.insert(index)
            || !ids.insert(id)
            || number == 0
            || !numbers.insert(number)
            || !matches!(state, "OPEN" | "CLOSED" | "MERGED")
            || (index == position
                && (id != target.id || number != target.number || state != "OPEN"))
        {
            return Err(INCOMPLETE);
        }
        open_below |= index < position && state == "OPEN";
    }

    if open_below {
        return Err("Stack has open PRs below this one. Merge them first");
    }
    Ok(())
}
