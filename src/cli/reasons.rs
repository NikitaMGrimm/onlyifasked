pub(super) const REASONS: &[(&str, &str)] = &[
    ("addressed_elsewhere", "the author addressed somebody else"),
    ("agent_error", "the answer agent failed"),
    ("agent_timeout", "the answer agent timed out"),
    (
        "agent_denied",
        "the answer agent failed: permission denied, check its key",
    ),
    (
        "agent_unavailable",
        "the answer agent failed: service unavailable",
    ),
    (
        "agent_invalid",
        "the answer agent returned an invalid response",
    ),
    (
        "agent_unsafe_link",
        "the reply contained an unsafe or unverified link",
    ),
    (
        "agent_too_large",
        "the answer agent input or response was too large",
    ),
    ("agent_limit", "the daily answer limit was reached"),
    ("agent_silent", "the agent chose silence"),
    (
        "already_answered",
        "the bot or another answer already replied",
    ),
    ("attachment_error", "an attachment could not be read safely"),
    (
        "below_threshold",
        "the filter found no question needing an answer",
    ),
    (
        "burst_limit",
        "too many questions were waiting for the filter",
    ),
    ("bot", "the author is another bot"),
    ("context_error", "recent channel history could not be read"),
    ("deleted", "the question was deleted"),
    ("dry_run", "would reply"),
    ("edited", "the question changed"),
    ("empty", "the message had no text or attachment"),
    ("empty_reply", "the proposed reply was empty"),
    ("expired", "the question was too old"),
    ("filter_limit", "the daily filter limit was reached"),
    (
        "filter_user_limit",
        "the author's hourly filter limit was reached",
    ),
    ("filter_error", "the question filter failed"),
    ("filter_timeout", "the question filter timed out"),
    (
        "filter_denied",
        "the question filter failed: permission denied, check its key",
    ),
    (
        "filter_unavailable",
        "the question filter failed: service unavailable",
    ),
    (
        "filter_invalid",
        "the question filter returned an invalid response",
    ),
    (
        "filter_too_large",
        "the question filter input or response was too large",
    ),
    (
        "history_gap",
        "the full channel history could not be confirmed",
    ),
    ("interrupted", "the previous run was interrupted"),
    ("invalid_verdict", "the agent returned an invalid answer"),
    (
        "not_first_post",
        "only the first post of a thread is considered here",
    ),
    ("not_mentioned", "the message did not mention the bot"),
    ("not_ready", "the Discord connection was not ready"),
    ("off", "this channel is disabled"),
    ("other_guild", "the message came from another server"),
    ("read_error", "Discord could not be read again"),
    ("replied", "somebody else already replied"),
    ("self", "the message was sent by this bot"),
    ("send_error", "the reply could not be sent"),
    ("sent", "the reply was sent"),
    ("shutdown", "the bot was asked to stop"),
    ("staff", "a staff member is handling this"),
    ("stream_error", "the Discord event stream broke"),
    ("system", "the message was a system event"),
    ("unconfirmed", "delivery could not be confirmed"),
    ("user_limit", "the author's hourly limit was reached"),
    ("webhook", "the message came from a webhook"),
    ("reply_too_long", "the proposed reply was too long"),
];

pub(super) fn explain(code: &str) -> Option<&'static str> {
    REASONS
        .iter()
        .find(|(key, _)| *key == code)
        .map(|(_, text)| *text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_public_reason_has_an_explanation() {
        for code in [
            "addressed_elsewhere",
            "agent_error",
            "agent_limit",
            "agent_silent",
            "already_answered",
            "attachment_error",
            "below_threshold",
            "burst_limit",
            "bot",
            "context_error",
            "deleted",
            "dry_run",
            "edited",
            "empty",
            "empty_reply",
            "expired",
            "filter_error",
            "filter_limit",
            "filter_user_limit",
            "history_gap",
            "interrupted",
            "invalid_verdict",
            "not_first_post",
            "not_mentioned",
            "not_ready",
            "off",
            "other_guild",
            "read_error",
            "replied",
            "self",
            "send_error",
            "sent",
            "shutdown",
            "staff",
            "stream_error",
            "system",
            "unconfirmed",
            "user_limit",
            "webhook",
            "reply_too_long",
        ] {
            assert!(explain(code).is_some(), "missing reason {code}");
        }
    }

    #[test]
    fn model_failures_explain_the_category() {
        for (code, message) in [
            ("timeout", "timed out"),
            ("denied", "permission denied"),
            ("unavailable", "service unavailable"),
            ("invalid", "invalid response"),
            ("too_large", "too large"),
        ] {
            for stage in ["filter", "agent"] {
                assert!(
                    explain(&format!("{stage}_{code}"))
                        .unwrap()
                        .contains(message)
                );
            }
        }
    }
}
