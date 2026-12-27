use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Deserialize, Serialize)]
struct Message {
    role: String,
    text: String,
}

#[derive(Default, Deserialize, Serialize)]
struct History {
    thread_id: Option<String>,
    messages: Vec<Message>,
}

#[derive(Default)]
struct Session {
    history: History,
    pid: Option<i32>,
    stopping: Option<Instant>,
    error: Option<String>,
}

struct Sessions {
    dir: PathBuf,
    entries: BTreeMap<PathBuf, Session>,
    load_error: Option<String>,
}

#[derive(Clone)]
pub struct Agents(Arc<Mutex<Sessions>>);

impl Agents {
    pub fn running(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .entries
            .values()
            .any(|session| session.pid.is_some())
    }

    pub fn new(dir: PathBuf) -> Self {
        let history = match fs::read(dir.join("agent-history.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error.to_string()),
        };
        let (entries, load_error) = match history {
            Ok(history) => (
                history
                    .into_iter()
                    .map(|(path, history)| {
                        (
                            path,
                            Session {
                                history,
                                ..Session::default()
                            },
                        )
                    })
                    .collect(),
                None,
            ),
            Err(error) => (
                BTreeMap::new(),
                Some(format!("Could not load agent history: {error}")),
            ),
        };
        Self(Arc::new(Mutex::new(Sessions {
            dir,
            entries,
            load_error,
        })))
    }

    pub fn snapshot(&self, path: &str) -> Value {
        let sessions = self.0.lock().unwrap();
        match worktree(path) {
            Ok(path) => {
                let session = sessions.entries.get(&path);
                json!({
                    "running": session.is_some_and(|session| session.pid.is_some()),
                    "messages": session.map(|session| session.history.messages.as_slice()).unwrap_or_default(),
                    "error": sessions.load_error.as_deref().or_else(|| session.and_then(|session| session.error.as_deref())),
                })
            }
            Err(error) => json!({ "running": false, "messages": [], "error": error }),
        }
    }

    pub fn send(
        &self,
        path: &str,
        prompt: String,
        model: &str,
        effort: &str,
    ) -> Result<(), String> {
        self.send_with(path, prompt, |path, id| codex(path, id, model, effort))
    }

    fn send_with(
        &self,
        path: &str,
        prompt: String,
        command: impl FnOnce(&Path, Option<&str>) -> Command,
    ) -> Result<(), String> {
        let path = worktree(path)?;
        if prompt.trim().is_empty() {
            return Err("Enter a message first.".into());
        }
        let mut sessions = self.0.lock().unwrap();
        if let Some(error) = &sessions.load_error {
            return Err(error.clone());
        }
        let session = sessions.entries.entry(path.clone()).or_default();
        if session.pid.is_some() {
            return Err("Codex is already running in this worktree.".into());
        }
        session.error = None;
        let mut child = command(&path, session.history.thread_id.as_deref())
            .spawn()
            .map_err(|error| format!("Could not start Codex: {error}"))?;
        session.history.messages.push(Message {
            role: "user".into(),
            text: prompt.clone(),
        });
        if let Err(error) = sessions.save() {
            let _ = child.kill();
            let _ = child.wait();
            sessions
                .entries
                .get_mut(&path)
                .unwrap()
                .history
                .messages
                .pop();
            return Err(error);
        }
        let session = sessions.entries.get_mut(&path).unwrap();
        session.pid = Some(child.id() as i32);
        session.stopping = None;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let (events, receiver) = mpsc::sync_channel(32);
        let diagnostics = Arc::new(Mutex::new(Vec::new()));
        let stderr_buffer = diagnostics.clone();
        thread::spawn(move || {
            let _ = stdin.write_all(prompt.as_bytes());
        });
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if events.send(line).is_err() {
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut stderr = stderr;
            let mut chunk = [0; 4096];
            while let Ok(count @ 1..) = stderr.read(&mut chunk) {
                let mut tail = stderr_buffer.lock().unwrap();
                tail.extend_from_slice(&chunk[..count]);
                let extra = tail.len().saturating_sub(8192);
                tail.drain(..extra);
            }
        });
        let agents = self.clone();
        thread::spawn(move || {
            let tick = Duration::from_millis(50);
            loop {
                match receiver.recv_timeout(tick) {
                    Ok(line) => agents.record(&path, &line),
                    Err(mpsc::RecvTimeoutError::Disconnected) => thread::sleep(tick),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                let mut sessions = agents.0.lock().unwrap();
                let status = match child.try_wait() {
                    Ok(None) => {
                        let session = &sessions.entries[&path];
                        if session
                            .stopping
                            .is_some_and(|start| start.elapsed() >= Duration::from_secs(1))
                        {
                            // Force termination if Codex did not handle the interrupt.
                            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                        }
                        continue;
                    }
                    Ok(Some(status)) => status,
                    Err(error) => {
                        let session = sessions.entries.get_mut(&path).unwrap();
                        session.pid = None;
                        session.error = Some(format!("Could not wait for Codex: {error}"));
                        break;
                    }
                };
                // The process may exit before the pipe reader delivers its final events.
                let deadline = Instant::now() + tick;
                while let Ok(line) =
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    sessions.record(&path, &line);
                }
                let session = sessions.entries.get_mut(&path).unwrap();
                session.pid = None;
                if session.stopping.is_some() {
                    session.error = Some("Codex run stopped.".into());
                } else if !status.success() && session.error.is_none() {
                    let stderr = diagnostics.lock().unwrap();
                    let details = String::from_utf8_lossy(&stderr);
                    let last_line = details.lines().rev().find(|line| !line.trim().is_empty());
                    session.error = Some(match last_line {
                        Some(line) => format!("Codex exited with {status}: {line}"),
                        None => format!("Codex exited with {status}."),
                    });
                }
                break;
            }
        });
        Ok(())
    }

    fn record(&self, path: &Path, line: &str) {
        self.0.lock().unwrap().record(path, line);
    }

    pub fn stop(&self, path: &str) -> Result<(), String> {
        let path = worktree(path)?;
        let mut sessions = self.0.lock().unwrap();
        if let Some(session) = sessions.entries.get_mut(&path)
            && let Some(pid) = session.pid
            && session.stopping.is_none()
        {
            // Every Codex invocation starts its own group so stop also reaches its subprocesses.
            if unsafe { libc::kill(-pid, libc::SIGINT) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(format!("Could not stop Codex: {error}"));
                }
            }
            session.stopping = Some(Instant::now());
        }
        Ok(())
    }
}

impl Sessions {
    fn save(&self) -> Result<(), String> {
        let history: BTreeMap<_, _> = self
            .entries
            .iter()
            .map(|(key, session)| (key, &session.history))
            .collect();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temporary = self
            .dir
            .join(format!("agent-history-{}-{stamp}.tmp", std::process::id()));
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            fs::create_dir_all(&self.dir)?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            let result = (|| {
                serde_json::to_writer(&mut file, &history)?;
                file.sync_all()?;
                fs::rename(&temporary, self.dir.join("agent-history.json"))?;
                Ok(())
            })();
            if result.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            result
        })();
        result.map_err(|error| format!("Could not save agent history: {error}"))
    }

    fn record(&mut self, path: &Path, line: &str) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let session = self.entries.get_mut(path).unwrap();
        match event["type"].as_str() {
            Some("thread.started") => {
                let Some(id) = event["thread_id"].as_str() else {
                    return;
                };
                session.history.thread_id = Some(id.into());
            }
            Some("item.completed") if event["item"]["type"] == "agent_message" => {
                let Some(text) = event["item"]["text"].as_str() else {
                    return;
                };
                session.history.messages.push(Message {
                    role: "assistant".into(),
                    text: text.into(),
                });
            }
            Some("turn.failed") => {
                session.error = Some(
                    event["error"]["message"]
                        .as_str()
                        .unwrap_or("Codex turn failed.")
                        .into(),
                );
                return;
            }
            _ => return,
        }
        if let Err(error) = self.save() {
            self.entries.get_mut(path).unwrap().error = Some(error);
        }
    }
}

fn worktree(path: &str) -> Result<PathBuf, String> {
    let path = Path::new(path);
    if !path.is_absolute() || !path.is_dir() {
        return Err("The worktree directory is unavailable.".into());
    }
    path.canonicalize()
        .map_err(|error| format!("Could not open worktree: {error}"))
}

#[derive(Deserialize, Serialize)]
struct Model {
    #[serde(rename(deserialize = "model"))]
    slug: String,
    #[serde(rename(deserialize = "displayName"))]
    display_name: String,
    hidden: bool,
    #[serde(rename(deserialize = "isDefault"))]
    is_default: bool,
    #[serde(rename(deserialize = "defaultReasoningEffort"))]
    default_effort: Option<String>,
    #[serde(rename(deserialize = "supportedReasoningEfforts"))]
    supported_reasoning_levels: Vec<Level>,
}

#[derive(Deserialize, Serialize)]
struct Level {
    #[serde(rename(deserialize = "reasoningEffort"))]
    effort: String,
    description: String,
}

fn visible_models(data: &Value) -> Result<Vec<Model>, String> {
    let mut models: Vec<Model> = serde_json::from_value(data.clone())
        .map_err(|e| format!("Invalid Codex model catalog: {e}"))?;
    models.retain(|model| !model.hidden);
    if models.is_empty() {
        return Err("Codex listed no available models.".into());
    }
    Ok(models)
}

fn choices(config: &Value, catalog: &Value) -> Result<Value, String> {
    let models = visible_models(&catalog["data"])?;
    let model = config["model"].as_str().or_else(|| {
        models
            .iter()
            .find(|m| m.is_default)
            .map(|m| m.slug.as_str())
    });
    Ok(json!({"models":models,"model":model,"effort":config["model_reasoning_effort"].as_str()}))
}

pub fn models(path: String) -> Result<Value, String> {
    let mut child = Command::new("codex")
        .arg("app-server")
        .current_dir(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start Codex: {e}"))?;
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut request = |id: u32, method: &str, params: Value| -> Result<Value, String> {
            writeln!(
                input,
                "{}",
                json!({"id":id,"method":method,"params":params})
            )
            .map_err(|e| e.to_string())?;
            for line in lines.by_ref() {
                let mut reply: Value = serde_json::from_str(&line.map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                if reply["id"] == id {
                    if reply["result"].is_null() {
                        return Err(format!("Codex {method} failed"));
                    }
                    return Ok(reply["result"].take());
                }
            }
            Err("Codex closed before returning model settings.".into())
        };
        let mut load = || {
            request(
                1,
                "initialize",
                json!({"clientInfo":{"name":"bbui","version":env!("CARGO_PKG_VERSION")}}),
            )?;
            let config = request(2, "config/read", json!({"cwd":path}))?;
            let catalog = request(3, "model/list", json!({}))?;
            choices(&config["config"], &catalog)
        };
        let _ = tx.send(load());
    });
    let result = rx.recv_timeout(Duration::from_secs(8));
    let _ = child.kill();
    let _ = child.wait();
    result.map_err(|_| "Could not load Codex settings in time.".to_string())?
}

fn codex(path: &Path, thread_id: Option<&str>, model: &str, effort: &str) -> Command {
    let mut command = Command::new("codex");
    command.args([
        "-a",
        "never",
        "exec",
        "--sandbox",
        "workspace-write",
        "--json",
    ]);
    if thread_id.is_some() {
        command.arg("resume");
    }
    if !model.is_empty() {
        command.arg(format!("--model={model}"));
    }
    if !effort.is_empty() {
        command.arg(format!("--effort={effort}"));
    }
    if let Some(thread_id) = thread_id {
        command.args(["--", thread_id]);
    }
    command
        .arg("-")
        .current_dir(path)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_reopens_with_only_the_selected_worktree_messages() {
        let dir = std::env::temp_dir().join(format!("bbui-agent-test-{}", std::process::id()));
        let tree = dir.join("tree");
        let other = dir.join("other");
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&other).unwrap();
        let tree = tree.canonicalize().unwrap();
        let agents = Agents::new(dir.clone());
        agents
            .0
            .lock()
            .unwrap()
            .entries
            .insert(tree.clone(), Session::default());
        agents.record(
            &tree,
            r#"{"type":"thread.started","thread_id":"test-thread"}"#,
        );
        agents.record(
            &tree,
            r#"{"type":"item.completed","item":{"type":"reasoning","text":"internal"}}"#,
        );
        agents.record(
            &tree,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"Ready."}}"#,
        );
        agents.record(
            &tree,
            r#"{"type":"turn.failed","error":{"message":"Test failure"}}"#,
        );
        assert_eq!(
            agents.snapshot(tree.to_str().unwrap())["error"],
            "Test failure"
        );
        let reopened = Agents::new(dir.clone());
        assert_eq!(
            reopened.snapshot(tree.to_str().unwrap()),
            json!({
                "running": false,
                "messages": [{"role": "assistant", "text": "Ready."}],
                "error": null,
            })
        );
        assert_eq!(
            reopened.snapshot(other.to_str().unwrap())["messages"],
            json!([])
        );
        assert_eq!(
            reopened.0.lock().unwrap().entries[&tree]
                .history
                .thread_id
                .as_deref(),
            Some("test-thread")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stream_and_stop_a_local_test_process() {
        let dir = std::env::temp_dir().join(format!("bbui-agent-stream-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let tree = dir.to_str().unwrap();
        let agents = Agents::new(dir.clone());
        agents.send_with(tree, "First prompt".into(), |path, thread_id| {
            assert_eq!(thread_id, None);
            let mut command = Command::new("/bin/sh");
            command.args(["-c", r#"
                [ "$(cat)" = 'First prompt' ] || exit 1
                printf '%s\n' '{"type":"thread.started","thread_id":"test-thread"}' '{"type":"item.completed","item":{"type":"agent_message","text":"Result"}}'
                exec sleep 30
            "#]);
            command.current_dir(path).process_group(0).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            command
        }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snapshot = agents.snapshot(tree);
            assert_eq!(snapshot["running"], true);
            if snapshot["messages"].as_array().unwrap().len() == 2 {
                assert_eq!(snapshot["messages"][1]["text"], "Result");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Timed out waiting for JSON output"
            );
            thread::sleep(Duration::from_millis(10));
        }
        agents.stop(tree).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while agents.snapshot(tree)["running"] == true {
            assert!(
                Instant::now() < deadline,
                "Timed out waiting for cancellation"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(agents.snapshot(tree)["error"], "Codex run stopped.");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn configured_defaults_override_catalog_defaults() {
        let config = json!({"model":"custom","model_reasoning_effort":"medium"});
        let catalog = json!({"data":[{"model":"sample","displayName":"Sample","isDefault":true,
            "hidden":false,"defaultReasoningEffort":"low","supportedReasoningEfforts":[]}]});
        let choices = choices(&config, &catalog).unwrap();
        assert_eq!(choices["model"], "custom");
        assert_eq!(choices["effort"], "medium");
    }

    #[test]
    fn catalog_excludes_hidden_models_and_keeps_model_specific_efforts() {
        let models = visible_models(&json!([
            {"model":"internal","displayName":"Hidden","hidden":true,"isDefault":false,"supportedReasoningEfforts":[]},
            {"model":"sample","displayName":"Sample","hidden":false,"isDefault":true,
             "supportedReasoningEfforts":[{"reasoningEffort":"low","description":"Quick"}]}
        ])).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].slug, "sample");
        assert_eq!(models[0].supported_reasoning_levels[0].effort, "low");
    }

    #[test]
    fn selections_apply_to_new_and_resumed_turns() {
        for thread in [None, Some("thread-id")] {
            let cmd = codex(Path::new("/tmp/tree"), thread, "sample", "high");
            let args: Vec<_> = cmd
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .take_while(|arg| *arg != "--")
                .collect();
            assert!(args.contains(&"--model=sample"));
            assert!(args.contains(&"--effort=high"));
        }
    }

    #[test]
    fn resume_uses_the_explicit_thread_and_workspace_sandbox() {
        let command = codex(Path::new("/tmp/tree"), Some("thread-id"), "", "");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "-a",
                "never",
                "exec",
                "--sandbox",
                "workspace-write",
                "--json",
                "resume",
                "--",
                "thread-id",
                "-"
            ]
        );
        assert_eq!(command.get_current_dir(), Some(Path::new("/tmp/tree")));
    }
}
