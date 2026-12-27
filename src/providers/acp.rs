use super::process::{ProcessGroup, command};
use super::stdio_rpc::write_json_line;
use super::{Request, SessionStrategy};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};

enum Message {
    Call {
        method: &'static str,
        params: Value,
        reply: oneshot::Sender<Result<Value>>,
        updates: Option<(String, mpsc::UnboundedSender<Value>)>,
    },
    Cancel(String),
}

#[derive(Clone)]
pub(super) struct Client {
    repo: String,
    messages: mpsc::UnboundedSender<Message>,
    add_dirs: bool,
}

fn parse_capabilities(init: &Value) -> Result<bool> {
    let caps = &init["agentCapabilities"]["sessionCapabilities"];
    if caps["fork"].is_null() || caps["fork"] == false {
        bail!("AGY ACP cannot fork sessions");
    }
    Ok(!caps["additionalDirectories"].is_null() && caps["additionalDirectories"] != false)
}

fn server_request_reply(method: &str, id: &Value) -> Value {
    if method == "session/request_permission" {
        json!({"jsonrpc":"2.0", "id":id, "result":{"outcome":{"outcome":"cancelled"}}})
    } else {
        json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32601,"message":"Client method unavailable"}})
    }
}

fn rpc_result(row: &Value) -> Result<Value> {
    if row["error"].is_null() {
        Ok(row["result"].clone())
    } else {
        Err(anyhow!(
            "{}",
            row["error"]["message"].as_str().unwrap_or("AGY ACP error")
        ))
    }
}

fn collect_updates(updates: &[Value], result: &Result<Value>, id: &str) -> (String, Value) {
    let mut text = String::new();
    let mut usage = Value::Null;
    for update in updates {
        if update["sessionUpdate"] == "agent_message_chunk"
            && update["content"]["type"] == "text"
            && let Some(chunk) = update["content"]["text"].as_str()
        {
            text.push_str(chunk);
        }
        if let Some(tokens) = update["_meta"]["antigravity"]
            .get("turnUsage")
            .filter(|v| !v.is_null())
        {
            usage = tokens.clone();
        }
    }
    if let Ok(result) = result
        && let Some(tokens) = result.get("usage").filter(|v| !v.is_null())
    {
        usage = tokens.clone();
    }
    let mut report = json!({"sessionId": id});
    for (field, key) in [
        ("input", "inputTokens"),
        ("cached", "cachedReadTokens"),
        ("output", "outputTokens"),
    ] {
        if let Some(tokens) = usage.get(key) {
            report[field] = tokens.clone();
        }
    }
    (text, report)
}

fn parse_response(result: &Value, text: &str) -> Result<Value> {
    if result["stopReason"] != "end_turn" {
        bail!(
            "AGY stopped: {}",
            result["stopReason"].as_str().unwrap_or("undefined")
        );
    }
    let trimmed = text.trim();
    let trimmed = trimmed
        .strip_prefix("```")
        .map(|text| text.strip_prefix("json").unwrap_or(text).trim_start())
        .unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix("```").unwrap_or(trimmed);
    Ok(serde_json::from_str(trimmed)?)
}

impl Client {
    pub(super) async fn new(repo: &str) -> Result<Self> {
        let mut child = command("agy", repo)
            .args(["acp", "--sandbox"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let group = ProcessGroup(child.id());
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let (messages, mut requests) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _child = child;
            let _group = group;
            let mut next = 0u64;
            let mut pending = HashMap::new();
            let mut updates = HashMap::new();
            loop {
                let message = tokio::select! {
                    request = requests.recv() => match request {
                        Some(Message::Call {method, params, reply, updates: subscriber}) => {
                            next += 1;
                            if let Some((session_id, subscriber)) = subscriber {
                                updates.insert(session_id, subscriber);
                            }
                            pending.retain(|_, reply: &mut oneshot::Sender<Result<Value>>| !reply.is_closed());
                            updates.retain(|_, subscriber| !subscriber.is_closed());
                            pending.insert(next, reply);
                            json!({"jsonrpc":"2.0", "id":next, "method":method, "params":params})
                        }
                        Some(Message::Cancel(id)) => json!({"jsonrpc":"2.0", "method":"session/cancel","params":{"sessionId":id}}),
                        None => break,
                    },
                    row = stdout.next_line() => {
                        let Ok(Some(row)) = row else { break };
                        let Ok(row) = serde_json::from_str::<Value>(&row) else { continue };
                        if let Some(method) = row["method"].as_str() {
                            if method == "session/update"
                                && let Some(id) = row["params"]["sessionId"].as_str()
                                && let Some(subscriber) = updates.get(id) {
                                let _ = subscriber.send(row["params"]["update"].clone());
                            }
                            let Some(id) = row.get("id") else { continue };
                            server_request_reply(method, id)
                        } else {
                            if let Some(reply) = row["id"].as_u64().and_then(|id| pending.remove(&id)) {
                                let _ = reply.send(rpc_result(&row));
                            }
                            continue;
                        }
                    }
                };
                if write_json_line(&mut stdin, &message).await.is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            repo: repo.into(),
            messages,
            add_dirs: false,
        };
        let init = client.call("initialize", json!({
            "protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name":"bb","version":"1"}
        })).await?;
        client.add_dirs = parse_capabilities(&init)?;
        Ok(client)
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        self.rpc(method, params, None, Duration::from_secs(10))
            .await
    }

    async fn rpc(
        &self,
        method: &'static str,
        params: Value,
        updates: Option<(String, mpsc::UnboundedSender<Value>)>,
        timeout: Duration,
    ) -> Result<Value> {
        let (reply, response) = oneshot::channel();
        self.messages
            .send(Message::Call {
                method,
                params,
                reply,
                updates,
            })
            .map_err(|_| anyhow!("AGY ACP stopped"))?;
        tokio::time::timeout(timeout, response)
            .await
            .with_context(|| format!("AGY ACP timed out: {method}"))?
            .context("AGY ACP stopped")?
    }

    pub(super) async fn generate(
        &self,
        model: &str,
        effort: &str,
        req: Request,
        usage: &mut Value,
    ) -> Result<Value> {
        let mut options = json!({"cwd": self.repo, "mcpServers": []});
        if self.add_dirs
            && let Some(dir) = &req.patch_dir
        {
            options["additionalDirectories"] = json!([dir]);
        }
        let method = match &req.strategy {
            SessionStrategy::Fork(id) => {
                options["sessionId"] = json!(id);
                "session/fork"
            }
            SessionStrategy::Resume(id) => {
                options["sessionId"] = json!(id);
                "session/resume"
            }
            SessionStrategy::Fresh => "session/new",
        };
        let opened = self.call(method, options).await?;
        let id = opened["sessionId"]
            .as_str()
            .or(match &req.strategy {
                SessionStrategy::Resume(id) => Some(id.as_str()),
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .context("AGY did not return a session ID")?;
        let result = self.prompt(id, model, effort, &req, usage).await;
        let _ = self.call("session/close", json!({"sessionId":id})).await;
        result
    }

    async fn prompt(
        &self,
        id: &str,
        model: &str,
        effort: &str,
        req: &Request,
        attempt_usage: &mut Value,
    ) -> Result<Value> {
        self.call("session/set_mode", json!({"sessionId":id, "modeId":"plan"}))
            .await?;
        for (key, value) in [("model", model), ("thought_level", effort)] {
            if !value.is_empty() {
                self.call(
                    "session/set_config_option",
                    json!({"sessionId":id,"configId":key,"value":value}),
                )
                .await?;
            }
        }
        if req.cancel.is_cancelled() {
            bail!("Cancelled");
        }
        let (sender, mut updates) = mpsc::unbounded_channel();
        let text = format!(
            "{}\nReturn only JSON matching this schema:\n{}",
            req.prompt, req.schema
        );
        let mut response = std::pin::pin!(self.rpc(
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":text}]}),
            Some((id.into(), sender)),
            Duration::from_secs(540),
        ));
        let result = tokio::select! {
            biased;
            result = &mut response => result,
            _ = req.cancel.cancelled() => {
                let _ = self.messages.send(Message::Cancel(id.into()));
                // Give AGY time to return the stopped turn, including its usage.
                tokio::time::timeout(Duration::from_secs(5), &mut response).await
                    .unwrap_or_else(|_| Err(anyhow!("Cancelled")))
            }
        };
        let mut received = Vec::new();
        while let Ok(update) = updates.try_recv() {
            received.push(update);
        }
        let (text, report) = collect_updates(&received, &result, id);
        *attempt_usage = report;
        if req.cancel.is_cancelled() {
            bail!("Cancelled");
        }
        let result = result?;
        parse_response(&result, &text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_capabilities_requires_fork_and_reads_additional_directories() {
        assert_eq!(
            parse_capabilities(&json!({})).unwrap_err().to_string(),
            "AGY ACP cannot fork sessions"
        );
        assert_eq!(
            parse_capabilities(&json!({
                "agentCapabilities": {"sessionCapabilities": {"fork": false}}
            }))
            .unwrap_err()
            .to_string(),
            "AGY ACP cannot fork sessions"
        );
        assert!(
            !parse_capabilities(&json!({
                "agentCapabilities": {"sessionCapabilities": {"fork": {}}}
            }))
            .unwrap()
        );
        assert!(parse_capabilities(&json!({
            "agentCapabilities": {"sessionCapabilities": {"fork": true, "additionalDirectories": true}}
        }))
        .unwrap());
    }

    #[test]
    fn server_request_reply_cancels_permission_and_rejects_unknown_methods() {
        assert_eq!(
            server_request_reply("session/request_permission", &json!(7)),
            json!({"jsonrpc": "2.0", "id": 7, "result": {"outcome": {"outcome": "cancelled"}}})
        );
        assert_eq!(
            server_request_reply("fs/read_text_file", &json!("req-1")),
            json!({"jsonrpc": "2.0", "id": "req-1", "error": {"code": -32601, "message": "Client method unavailable"}})
        );
    }

    #[test]
    fn rpc_result_extracts_result_or_error_with_fallback() {
        assert_eq!(
            rpc_result(&json!({"id": 1, "result": {"ok": true}})).unwrap(),
            json!({"ok": true})
        );
        assert_eq!(
            rpc_result(&json!({"id": 1, "error": {"message": "boom"}}))
                .unwrap_err()
                .to_string(),
            "boom"
        );
        assert_eq!(
            rpc_result(&json!({"id": 1, "error": {"code": -32000}}))
                .unwrap_err()
                .to_string(),
            "AGY ACP error"
        );
    }

    #[test]
    fn collect_updates_assembles_chunks_and_prefers_result_usage_over_turn_usage() {
        let updates = vec![
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "{\"a\":"}
            }),
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "image", "text": "ignored"}
            }),
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "1}"},
                "_meta": {"antigravity": {"turnUsage": {"inputTokens": 10, "cachedReadTokens": 2, "outputTokens": 3}}}
            }),
        ];

        // Fallback to turnUsage when result has no usage
        let (text, report) =
            collect_updates(&updates, &Ok(json!({"stopReason": "end_turn"})), "s1");
        assert_eq!(text, "{\"a\":1}");
        assert_eq!(
            report,
            json!({"sessionId": "s1", "input": 10, "cached": 2, "output": 3})
        );

        // Result usage overrides turnUsage
        let (_, overridden) = collect_updates(
            &updates,
            &Ok(json!({
                "stopReason": "end_turn",
                "usage": {"inputTokens": 50, "outputTokens": 20}
            })),
            "s1",
        );
        assert_eq!(
            overridden,
            json!({"sessionId": "s1", "input": 50, "output": 20})
        );
    }

    #[test]
    fn parse_response_strips_code_fences_and_checks_stop_reason() {
        let ok = json!({"stopReason": "end_turn"});
        assert_eq!(
            parse_response(&ok, "  ```json\n{\"comments\":[]}\n```  ").unwrap(),
            json!({"comments": []})
        );
        assert_eq!(
            parse_response(&ok, "```\n{\"ok\":true}\n```").unwrap(),
            json!({"ok": true})
        );
        assert!(parse_response(&ok, "not json").is_err());

        assert_eq!(
            parse_response(&json!({"stopReason": "max_tokens"}), "{}")
                .unwrap_err()
                .to_string(),
            "AGY stopped: max_tokens"
        );
        assert_eq!(
            parse_response(&json!({}), "{}").unwrap_err().to_string(),
            "AGY stopped: undefined"
        );
    }
}
