//! `chat binding-health` (#3056): the fresh, read-only form of the
//! document the running bridge publishes. The read model and its
//! privacy rules live in `chat_runtime::binding_health`; this
//! module only opens the state without recovery writes and renders
//! the same document as text.

use super::*;

/// One binding-health report in both forms. The document carries
/// no raw token, so the CLI's normal JSON path is safe even under
/// `--show-tokens`, and the text is rendered from that document
/// alone.
pub struct BindingHealthReport {
    /// Schema `agentctl-chat-binding-health/v1` document.
    pub document: Value,
    /// Human form of the same document.
    pub text: String,
}

/// Compute one bridge's binding health fresh, read-only, against
/// `registry`. Neither Herdr nor the provider is contacted, and
/// nothing is written: the published file stays the running
/// bridge's. An unreadable bridge, bindings file, repoint, or
/// request record fails; registry trouble and broken bindings are
/// data in the document, so a produced document always exits 0.
pub fn binding_health(
    registry: &Path,
    state_root: &Path,
) -> Result<BindingHealthReport, ChatServiceError> {
    let state = BridgeState::inspect(state_root).map_err(|error| {
        ChatServiceError::Generation(format!(
            "reading binding health in {}: {error}",
            state_root.display()
        ))
    })?;
    let document = state
        .binding_health_document(registry, None)
        .map_err(|error| {
            ChatServiceError::Generation(format!(
                "reading binding health in {}: {error}",
                state_root.display()
            ))
        })?;
    let text = render(&document);
    Ok(BindingHealthReport { document, text })
}

/// Record text made safe for one terminal line, as `chat stranded`
/// shows it: whitespace runs collapse and controls are escaped, so
/// an id or name from a file cannot forge a line or move the cursor.
fn shown(text: &str) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    agent_queue::text::show_controls(&words).text.into_owned()
}

fn word<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("-")
}

fn shown_word(value: &Value, key: &str) -> String {
    shown(word(value, key))
}

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn millis(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_u64)
        .map_or_else(|| "-".to_owned(), |at| at.to_string())
}

fn render(document: &Value) -> String {
    let bridge = &document["bridge"];
    let target = &bridge["target"];
    let requests = &bridge["requests"];
    let mut text = format!(
        "binding health as_of_millis={} registry={} target={} target_health={} \
         target_lifecycle={} undelivered={} stalled={} uncertain={} \
         oldest_undelivered_at_millis={}\n",
        number(document, "as_of_millis"),
        word(bridge, "registry_status"),
        shown_word(target, "agent_name"),
        word(target, "health"),
        word(target, "lifecycle"),
        number(requests, "undelivered"),
        number(requests, "stalled"),
        number(requests, "uncertain"),
        millis(requests, "oldest_undelivered_at_millis"),
    );
    let channels: Vec<String> = bridge["channel_ids"]
        .as_array()
        .map(|channels| {
            channels
                .iter()
                .filter_map(Value::as_str)
                .map(shown)
                .collect()
        })
        .unwrap_or_default();
    text.push_str(&format!("channels: {}\n", channels.join(", ")));
    let repoint = &bridge["repoint"];
    match repoint.get("last") {
        Some(last) if last.is_object() => text.push_str(&format!(
            "repoint pending={} last={} -> {} at_millis={}\n",
            repoint["pending"].as_bool().unwrap_or(false),
            shown_word(last, "from_agent"),
            shown_word(last, "to_agent"),
            number(last, "at_millis"),
        )),
        _ => text.push_str(&format!(
            "repoint pending={} last=none\n",
            repoint["pending"].as_bool().unwrap_or(false)
        )),
    }
    let rows = document["bindings"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        text.push_str("no current bindings\n");
    }
    for row in &rows {
        let resolution = &row["resolution"];
        let route = &row["admission_route"];
        text.push_str(&format!(
            "{} health={} state={} stored={} current={} resolution={} lifecycle={} \
             route={}:{} undelivered={}",
            shown_word(row, "thread_id"),
            word(row, "health"),
            word(row, "state"),
            shown_word(row, "stored_agent_name"),
            shown_word(resolution, "current_agent_name"),
            word(resolution, "status"),
            word(resolution, "lifecycle"),
            word(route, "kind"),
            shown_word(route, "agent_name"),
            number(&row["requests"], "undelivered"),
        ));
        if row["ended_reason_code"].is_string() {
            text.push_str(&format!(
                " ended_reason_code={} ended_at_millis={}",
                word(row, "ended_reason_code"),
                millis(row, "ended_at_millis"),
            ));
        }
        if row["superseded_by_thread_id"].is_string() {
            text.push_str(&format!(
                " superseded_by={}",
                shown_word(row, "superseded_by_thread_id")
            ));
        }
        if row["notice_pending"].as_bool().unwrap_or(false) {
            text.push_str(" notice_pending=true");
        }
        text.push('\n');
    }
    for anomaly in document["anomalies"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        text.push_str(&format!(
            "anomaly {} channel={} thread={}\n",
            word(&anomaly, "code"),
            shown_word(&anomaly, "channel_id"),
            shown_word(&anomaly, "thread_id"),
        ));
    }
    text
}
