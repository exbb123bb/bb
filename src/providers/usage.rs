use super::process;
use super::stdio_rpc::JsonLineTransport;
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, time::Duration};

#[derive(Clone, Copy)]
pub(crate) enum Provider {
    Codex,
    Claude,
    Agy,
}

impl Provider {
    pub const ALL: [Self; 3] = [Self::Codex, Self::Claude, Self::Agy];

    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Agy => "Agy",
        }
    }

    pub async fn limits(self) -> Vec<Limit> {
        let home = env::var("HOME").unwrap_or_else(|_| "/".into());
        tokio::time::timeout(Duration::from_secs(15), async {
            match self {
                Self::Codex => codex(&home).await,
                Self::Claude => claude(&home).await,
                Self::Agy => agy(&home).await,
            }
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
    }
}

pub(crate) struct Limit {
    pub label: String,
    used_percent: f64,
    pub resets_at: Option<DateTime<Utc>>,
}

impl Limit {
    pub fn percent(&self) -> f64 {
        self.used_percent.clamp(0.0, 100.0)
    }
}

struct Protocol(JsonLineTransport);

impl Protocol {
    fn open(tool: &str, home: &str, args: &[&str]) -> Result<Self> {
        Ok(Self(JsonLineTransport::spawn(tool, home, args)?))
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        self.0.send(message).await
    }

    async fn receive(&mut self, matching: impl Fn(&Value) -> bool) -> Result<Value> {
        self.0.receive(matching).await
    }

    async fn codex_request(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id": id, "method": method, "params": params}))
            .await?;
        let mut reply = self
            .receive(|message| message["id"].as_u64() == Some(id))
            .await?;
        ensure!(
            reply["error"].is_null() && reply["result"].is_object(),
            "Codex quota request failed"
        );
        Ok(reply["result"].take())
    }

    async fn claude_request(&mut self, id: &str, request: Value) -> Result<Value> {
        self.send(json!({"type": "control_request", "request_id": id, "request": request}))
            .await?;
        let mut reply = self
            .receive(|message| {
                message["type"] == "control_response" && message["response"]["request_id"] == id
            })
            .await?;
        let response = &mut reply["response"];
        ensure!(
            response["subtype"] == "success" && response["response"].is_object(),
            "Claude quota request failed"
        );
        Ok(response["response"].take())
    }
}

async fn codex(home: &str) -> Result<Vec<Limit>> {
    let mut protocol = Protocol::open("codex", home, &["app-server"])?;
    protocol
        .codex_request(
            0,
            "initialize",
            json!({
                "clientInfo": {"name": "bb", "version": env!("CARGO_PKG_VERSION")}
            }),
        )
        .await?;
    protocol
        .send(json!({"method": "initialized", "params": {}}))
        .await?;
    let account = protocol.codex_request(2, "account/read", json!({})).await?;
    ensure!(
        account["account"]["type"] == "chatgpt",
        "Codex requires a ChatGPT login for quotas"
    );
    let reply = protocol
        .codex_request(1, "account/rateLimits/read", json!({}))
        .await?;
    Ok(codex_limits(&reply))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexWindow {
    used_percent: f64,
    window_duration_mins: Option<u64>,
    resets_at: Option<i64>,
}

fn codex_limits(reply: &Value) -> Vec<Limit> {
    let named = &reply["rateLimitsByLimitId"]["codex"];
    let windows = if named.is_null() {
        &reply["rateLimits"]
    } else {
        named
    };
    let mut limits: Vec<_> = [("primary", 300), ("secondary", 10080)]
        .into_iter()
        .filter_map(|(name, fallback)| {
            let window: CodexWindow = CodexWindow::deserialize(&windows[name]).ok()?;
            let minutes = window.window_duration_mins.unwrap_or(fallback);
            let (order, label) = match minutes {
                300 => (0, "5-hour".into()),
                10080 => (1, "Weekly".into()),
                _ => (2, format!("{minutes}-minute")),
            };
            Some((
                order,
                Limit {
                    label,
                    used_percent: window.used_percent,
                    resets_at: window
                        .resets_at
                        .and_then(|seconds| DateTime::from_timestamp(seconds, 0)),
                },
            ))
        })
        .collect();
    limits.sort_by_key(|(order, _)| *order);
    limits.into_iter().map(|(_, limit)| limit).collect()
}

async fn claude(home: &str) -> Result<Vec<Limit>> {
    let mut protocol = Protocol::open(
        "claude",
        home,
        &[
            "--safe-mode",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--tools",
            "",
            "--no-session-persistence",
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
    )?;
    protocol
        .claude_request("initialize", json!({"subtype": "initialize"}))
        .await?;
    let usage = protocol
        .claude_request(
            "usage",
            json!({"subtype": "get_usage", "skip_behaviors": true}),
        )
        .await?;
    Ok(claude_limits(&usage))
}

#[derive(Deserialize)]
struct ClaudeWindow {
    utilization: f64,
    resets_at: Option<String>,
}

fn parse_reset(reset: Option<String>) -> Option<DateTime<Utc>> {
    Some(DateTime::parse_from_rfc3339(&reset?).ok()?.to_utc())
}

fn claude_limits(reply: &Value) -> Vec<Limit> {
    if reply["rate_limits_available"] != true {
        return Vec::new();
    }
    reply["rate_limits"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| {
            let window: ClaudeWindow = ClaudeWindow::deserialize(value).ok()?;
            let label = match name.as_str() {
                "five_hour" => "5-hour".into(),
                "seven_day" => "Weekly".into(),
                "seven_day_opus" => "Weekly · Opus".into(),
                "seven_day_sonnet" => "Weekly · Sonnet".into(),
                "seven_day_oauth_apps" => "Weekly · apps".into(),
                _ => name.replace('_', " "),
            };
            Some(Limit {
                label,
                used_percent: window.utilization,
                resets_at: parse_reset(window.resets_at),
            })
        })
        .collect()
}

async fn agy(home: &str) -> Result<Vec<Limit>> {
    let output = process::run(
        "agy",
        home,
        vec!["usage".into(), "--json".into()],
        String::new(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await?;
    ensure!(output.status?.success(), "Agy quota request failed");
    Ok(agy_limits(&serde_json::from_slice(&output.out)?))
}

#[derive(Deserialize)]
struct AgyGroup {
    #[serde(default)]
    name: String,
    #[serde(default)]
    buckets: Vec<Value>,
}

#[derive(Deserialize)]
struct AgyBucket {
    id: Option<String>,
    name: Option<String>,
    window: Option<String>,
    remaining_fraction: f64,
    reset_time: Option<String>,
}

fn agy_limits(reply: &Value) -> Vec<Limit> {
    if reply["status"] != "SUCCESS" || reply["command"]["name"] != "usage" {
        return Vec::new();
    }
    let Some(groups) = reply["command"]["data"]["groups"].as_array() else {
        return Vec::new();
    };
    let groups: Vec<AgyGroup> = groups
        .iter()
        .filter_map(|group| AgyGroup::deserialize(group).ok())
        .collect();
    let gemini = groups
        .iter()
        .find(|group| group.name.to_ascii_lowercase().contains("gemini"));
    let buckets = groups.iter().flat_map(|group| {
        group.buckets.iter().filter(|bucket| match gemini {
            Some(gemini) => std::ptr::eq(group, gemini),
            None => bucket["id"]
                .as_str()
                .is_some_and(|id| id.to_ascii_lowercase().starts_with("gemini-")),
        })
    });
    let mut limits: Vec<_> = buckets
        .filter_map(|bucket| {
            let bucket: AgyBucket = AgyBucket::deserialize(bucket).ok()?;
            let (order, label) = match bucket.id.as_deref() {
                Some("gemini-5h") => (0, "5-hour".into()),
                Some("gemini-weekly") => (1, "Weekly".into()),
                _ => (2, bucket.name.or(bucket.window).or(bucket.id)?),
            };
            if label.is_empty() {
                return None;
            }
            Some((
                order,
                Limit {
                    label,
                    used_percent: (1.0 - bucket.remaining_fraction) * 100.0,
                    resets_at: parse_reset(bucket.reset_time),
                },
            ))
        })
        .collect();
    limits.sort_by_key(|(order, _)| *order);
    limits.into_iter().map(|(_, limit)| limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_uses_named_limits_and_orders_known_windows() {
        let limits = codex_limits(&json!({
            "rateLimitsByLimitId": {"codex": {
                "primary": {"usedPercent": 50, "windowDurationMins": 10080, "resetsAt": 3700},
                "secondary": {"usedPercent": 10, "windowDurationMins": 300, "resetsAt": 60}
            }},
            "rateLimits": {"primary": {"usedPercent": 99}}
        }));
        assert_eq!(limits[0].label, "5-hour");
        assert_eq!(limits[0].percent(), 10.0);
        assert_eq!(limits[0].resets_at.unwrap().timestamp(), 60);
        assert_eq!(limits[1].label, "Weekly");
        assert_eq!(limits[1].percent(), 50.0);
        assert_eq!(limits[1].resets_at.unwrap().timestamp(), 3700);

        let limits = codex_limits(&json!({
            "rateLimits": {"primary": {"usedPercent": 30}, "secondary": null}
        }));
        assert_eq!(limits.len(), 1);
        assert_eq!(limits[0].label, "5-hour");
    }

    #[test]
    fn codex_handles_custom_window_secondary_fallback_and_negative_clamp() {
        let limits = codex_limits(&json!({
            "rateLimits": {
                "primary": {"usedPercent": -5.0, "windowDurationMins": 90},
                "secondary": {"usedPercent": 42.5}
            }
        }));
        assert_eq!(limits.len(), 2);
        assert_eq!(limits[0].label, "Weekly");
        assert_eq!(limits[0].percent(), 42.5);
        assert_eq!(limits[1].label, "90-minute");
        assert_eq!(limits[1].percent(), 0.0);
    }

    #[test]
    fn claude_preserves_usable_windows_and_parses_offset_resets() {
        let limits = claude_limits(&json!({
            "rate_limits_available": true,
            "rate_limits": {
                "seven_day_opus": {"utilization": 75, "resets_at": "1970-01-03T02:00:00+02:00"},
                "seven_day_sonnet": null,
                "future_window": {"utilization": 110, "resets_at": "1970-01-01T00:00:00Z"}
            }
        }));
        assert_eq!(limits.len(), 2);
        assert_eq!(limits[0].label, "Weekly · Opus");
        assert_eq!(limits[0].resets_at.unwrap().timestamp(), 172800);
        assert_eq!(limits[1].label, "future window");
        assert_eq!(limits[1].percent(), 100.0);
        assert!(claude_limits(&json!({"rate_limits_available": false})).is_empty());
    }

    #[test]
    fn claude_maps_all_known_windows_and_clamps_negative_utilization() {
        let limits = claude_limits(&json!({
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": {"utilization": -10.0, "resets_at": "not-a-date"},
                "seven_day": {"utilization": 25.0},
                "seven_day_sonnet": {"utilization": 50.0},
                "seven_day_oauth_apps": {"utilization": 80.0}
            }
        }));
        let by_label: std::collections::HashMap<_, _> = limits
            .iter()
            .map(|l| (l.label.as_str(), (l.percent(), l.resets_at)))
            .collect();
        assert_eq!(by_label["5-hour"], (0.0, None));
        assert_eq!(by_label["Weekly"], (25.0, None));
        assert_eq!(by_label["Weekly · Sonnet"], (50.0, None));
        assert_eq!(by_label["Weekly · apps"], (80.0, None));
    }

    #[test]
    fn agy_prefers_the_gemini_group_and_can_find_ungrouped_gemini_buckets() {
        let grouped = json!({
            "status": "SUCCESS",
            "command": {"name": "usage", "data": {"groups": [
                {"name": "Other", "buckets": [{"id": "gemini-5h", "remaining_fraction": 0.1}]},
                {"name": "Gemini models", "buckets": [
                    {"id": "gemini-weekly", "remaining_fraction": 0.5},
                    {"id": "gemini-5h", "remaining_fraction": 0.75},
                    {"id": "gemini-broken", "remaining_fraction": null}
                ]}
            ]}}
        });
        let limits = agy_limits(&grouped);
        assert_eq!(limits.len(), 2);
        assert_eq!(limits[0].label, "5-hour");
        assert_eq!(limits[0].percent(), 25.0);
        assert_eq!(limits[1].label, "Weekly");
        let mut ungrouped = grouped;
        ungrouped["command"]["data"]["groups"][1]["name"] = json!("Other");
        let ungrouped_limits = agy_limits(&ungrouped);
        let labels: Vec<_> = ungrouped_limits.iter().map(|l| l.label.as_str()).collect();
        assert_eq!(labels, vec!["5-hour", "5-hour", "Weekly"]);
    }

    #[test]
    fn agy_validates_status_command_label_fallbacks_clamps_and_reset_time() {
        assert!(agy_limits(&json!({"status": "ERROR", "command": {"name": "usage"}})).is_empty());
        assert!(agy_limits(&json!({"status": "SUCCESS", "command": {"name": "other"}})).is_empty());

        let limits = agy_limits(&json!({
            "status": "SUCCESS",
            "command": {"name": "usage", "data": {"groups": [{
                "name": "Gemini",
                "buckets": [
                    {"id": "custom-1", "name": "Named", "window": "Win", "remaining_fraction": -0.2, "reset_time": "2026-01-01T00:00:00Z"},
                    {"id": "custom-2", "window": "WindowOnly", "remaining_fraction": 1.5, "reset_time": "invalid"},
                    {"id": "custom-3", "remaining_fraction": 0.4},
                    {"id": "", "remaining_fraction": 0.5}
                ]
            }]}}
        }));
        assert_eq!(limits.len(), 3);
        assert_eq!(limits[0].label, "Named");
        assert_eq!(limits[0].percent(), 100.0);
        assert!(limits[0].resets_at.is_some());
        assert_eq!(limits[1].label, "WindowOnly");
        assert_eq!(limits[1].percent(), 0.0);
        assert!(limits[1].resets_at.is_none());
        assert_eq!(limits[2].label, "custom-3");
        assert!((limits[2].percent() - 60.0).abs() < 1e-9);
    }
}
