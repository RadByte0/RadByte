//! Async Discord webhook embed formatting and event deduplication.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Configuration for optional Discord webhook notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookConfig {
    /// Target Discord webhook URL (empty disables notifications).
    pub url: String,
    /// Notify when a backend goes down or recovers.
    pub notify_backend_down: bool,
    /// Notify when an auto-update or hot-upgrade completes or rolls back.
    pub notify_updates: bool,
    /// Notify when per-IP rate limiting triggers repeatedly.
    pub notify_rate_limit: bool,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            notify_backend_down: true,
            notify_updates: true,
            notify_rate_limit: true,
        }
    }
}

/// Builds a JSON payload containing a single Discord embed.
#[must_use]
pub fn build_embed_payload(title: &str, description: &str, color: u32) -> String {
    serde_json::json!({
        "embeds": [{
            "title": title,
            "description": description,
            "color": color,
        }]
    })
    .to_string()
}

/// Rate-limits duplicate webhook event keys within a cooldown window.
#[derive(Debug)]
pub struct WebhookDeduplicator {
    cooldown: Duration,
    last_sent: Mutex<HashMap<String, Instant>>,
}

impl WebhookDeduplicator {
    /// Creates a new deduplicator with the given per-key `cooldown`.
    #[must_use]
    pub fn new(cooldown: Duration) -> Self {
        Self {
            cooldown,
            last_sent: Mutex::new(HashMap::new()),
        }
    }

    /// Returns `true` if `key` has not been sent within `cooldown` and records the send time.
    pub fn should_send(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut map = self
            .last_sent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = map.get(key)
            && now.duration_since(*prev) < self.cooldown
        {
            return false;
        }
        map.insert(key.to_owned(), now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_embed_payload_formats_valid_discord_json() {
        let raw = build_embed_payload("Backend Down", "mayak is unreachable", 0xFF0000);
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid json");
        let embed = &parsed["embeds"][0];
        assert_eq!(embed["title"], "Backend Down");
        assert_eq!(embed["description"], "mayak is unreachable");
        assert_eq!(embed["color"], 0xFF0000);
    }

    #[test]
    fn webhook_deduplicator_suppresses_duplicates_within_cooldown() {
        let dedup = WebhookDeduplicator::new(Duration::from_secs(30));
        assert!(dedup.should_send("backend_down:mayak"));
        assert!(!dedup.should_send("backend_down:mayak"));
        assert!(dedup.should_send("backend_up:mayak"));
    }
}
