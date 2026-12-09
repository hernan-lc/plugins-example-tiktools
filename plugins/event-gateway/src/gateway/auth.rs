//! Origin policy and token authentication.
//!
//! The persistent gateway token is accepted only as an
//! `Authorization: Bearer` header (HTTP) or inside the encrypted
//! WebSocket `auth` control message. It is never accepted from URL
//! query strings, which leak into logs, history, and referers.

use super::config::GatewayConfig;
use std::collections::HashMap;

/// Topics a widget-scoped credential may subscribe to. Widgets render
/// `live.event` alerts, ranking snapshots and `event.gap` markers; wildcards and every
/// other topic stay exclusive to the full gateway token.
pub(crate) const WIDGET_TOPICS: &[&str] = &[
    "live.event",
    "event.gap",
    "ranking.updated",
    "competition.result",
    "live.likes-ranking",
    "live.likes-ranking-full",
    "live.disconnected",
];

/// True only when the request origin is the gateway's own loopback origin
/// (the origin widget pages are served from). Unlike [`origin_allowed`],
/// an absent origin never qualifies: non-browser clients must still
/// authenticate with a token.
pub(crate) fn self_origin(origin: Option<&str>, config: &GatewayConfig) -> bool {
    origin.is_some_and(|origin| self_origins(config).iter().any(|own| own == origin))
}

/// Topics a widget document's behavior may subscribe to, mirroring the
/// runtime's behavior routing. `None` for unknown behavior types, which
/// the document endpoint refuses instead of guessing.
pub(crate) fn document_topics(behavior_type: &str) -> Option<Vec<String>> {
    let topics: &[&str] = match behavior_type {
        "alert" | "gift-combo" | "chat-list" => &["live.event", "event.gap"],
        "leaderboard" => &["live.likes-ranking-full", "live.disconnected", "event.gap"],
        "ranking" | "reveal" => &["ranking.updated", "competition.result", "event.gap"],
        _ => return None,
    };
    Some(topics.iter().map(|topic| topic.to_string()).collect())
}

pub(crate) fn widget_topics_allowed(topics: &[String]) -> bool {
    topics
        .iter()
        .all(|topic| WIDGET_TOPICS.contains(&topic.as_str()))
}

pub(crate) fn origin_allowed(origin: Option<&str>, config: &GatewayConfig) -> bool {
    origin.is_none_or(|origin| {
        config
            .allowed_origins
            .iter()
            .any(|allowed| allowed == origin)
            || self_origins(config).iter().any(|own| own == origin)
    })
}

/// The gateway's own loopback origins. Widget pages are served by the
/// gateway itself, so they must be allowed to connect back without manual
/// `allowedOrigins` edits. Both loopback spellings are always safe here:
/// the server only binds loopback, so a remote attacker can never mint
/// traffic carrying one of these origins.
pub(crate) fn self_origins(config: &GatewayConfig) -> [String; 3] {
    let port = config.port;
    let bound = match config.bind {
        std::net::IpAddr::V4(addr) => format!("http://{addr}:{port}"),
        std::net::IpAddr::V6(addr) => format!("http://[{addr}]:{port}"),
    };
    // Both loopback spellings: copied OBS URLs use 127.0.0.1, but a user
    // may hand-edit the host to localhost — either way the page was
    // served by this gateway, which only ever binds loopback.
    [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        bound,
    ]
}

pub(crate) fn authorization_token(headers: &HashMap<String, String>) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
}

pub(crate) fn authorized_http(headers: &HashMap<String, String>, config: &GatewayConfig) -> bool {
    authorization_token(headers).is_some_and(|token| tokens_equal(token, &config.token))
}

/// Compares bearer tokens without short-circuiting on the first
/// differing byte, so response timing does not reveal how much of a
/// guessed token matches the real one. An empty expected credential never
/// matches, so a missing stored secret fails closed instead of accepting
/// an empty guess.
pub(crate) fn tokens_equal(provided: &str, expected: &str) -> bool {
    let provided = provided.as_bytes();
    let expected = expected.as_bytes();
    if expected.is_empty() || provided.len() != expected.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in provided.iter().zip(expected.iter()) {
        difference |= left ^ right;
    }
    difference == 0
}
