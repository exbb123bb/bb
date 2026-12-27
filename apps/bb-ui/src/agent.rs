mod protocol;

use protocol::{Event, Server};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT: &str = "default";
const HISTORY: &str = "conversations.json";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Deserialize, Serialize)]
struct Message {
    role: String,
    text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    id: String,
    #[serde(default, rename = "type", skip_serializing_if = "String::is_empty")]
    kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    details: String,
}

impl Message {
    fn user(prompt: Prompt) -> Self {
        Self {
            role: "user".into(),
            text: prompt.text,
            id: prompt.id,
            kind: String::new(),
            status: String::new(),
            details: String::new(),
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct History {
    thread_id: Option<String>,
    messages: Vec<Message>,
    #[serde(default)]
    title: String,
}

pub struct Submission {
    pub prompt: String,
    pub model: String,
    pub effort: String,
    pub steer: bool,
}

struct Prompt {
    id: String,
    text: String,
    model: String,
    effort: String,
}

impl Prompt {
    fn input(&self) -> Value {
        json!([{"type":"text","text":self.text,"text_elements":[]}])
    }
}

#[derive(Default)]
struct Session {
    history: History,
    queue: VecDeque<Prompt>,
    worker: Option<mpsc::Sender<Event>>,
    running: bool,
    stopping: bool,
    forking: bool,
    turn: Option<String>,
    error: Option<String>,
}

impl Session {
    fn title(&self) -> &str {
        if !self.history.title.is_empty() {
            return &self.history.title;
        }
        self.history
            .messages
            .iter()
            .find(|m| m.role == "user")
            .and_then(|m| m.text.lines().next())
            .unwrap_or("New conversation")
    }

    fn summary(&self, id: &str) -> Value {
        let title: String = self.title().chars().take(100).collect();
        json!({
            "id": id, "title": title, "running": self.running || self.forking,
            "canFork": self.history.thread_id.is_some() && !self.running && !self.forking && !self.history.messages.is_empty(),
        })
    }

    fn preview(&self) -> Option<String> {
        if self.running || self.forking {
            return None;
        }
        let text = self.error.as_deref().or_else(|| {
            let last = self
                .history
                .messages
                .iter()
                .rev()
                .find(|m| m.role != "tool")?;
            (last.role == "assistant").then_some(last.text.as_str())
        })?;
        Some(text.chars().take(180).collect())
    }

    fn snapshot(&self, id: &str) -> Value {
        let mut summary = self.summary(id);
        summary["stopping"] = json!(self.stopping);
        summary["messages"] = json!(self.history.messages);
        summary["error"] = json!(self.error);
        summary["queued"] = json!(
            self.queue
                .iter()
                .map(|p| json!({"id":p.id,"text":p.text}))
                .collect::<Vec<_>>()
        );
        summary
    }
}

type Histories = BTreeMap<PathBuf, BTreeMap<String, History>>;
type Entries = BTreeMap<PathBuf, BTreeMap<String, Session>>;
type Change = Arc<dyn Fn(&Path) + Send + Sync>;

struct Sessions {
    dir: PathBuf,
    entries: Entries,
    load_error: Option<String>,
}

#[derive(Clone)]
pub struct Agents {
    sessions: Arc<Mutex<Sessions>>,
    change: Change,
}

#[derive(Default)]
pub struct WorktreeActivity {
    pub running: bool,
    pub inbox: Vec<Value>,
    pub conversations: Vec<Value>,
    pub session: Value,
}

impl Agents {
    pub fn running(&self) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .entries
            .values()
            .flat_map(BTreeMap::values)
            .any(|session| session.running || session.forking)
    }

    pub fn shutdown(&self) {
        let workers: Vec<_> = {
            let mut sessions = self.sessions.lock().unwrap();
            sessions
                .entries
                .values_mut()
                .flat_map(BTreeMap::values_mut)
                .filter_map(|session| session.worker.take())
                .collect()
        };
        for worker in workers {
            let (send, receive) = mpsc::channel();
            if worker.send(Event::Shutdown(send)).is_ok() {
                let _ = receive.recv_timeout(Duration::from_secs(2));
            }
        }
    }

    pub fn new(dir: PathBuf, change: impl Fn(&Path) + Send + Sync + 'static) -> Self {
        let (histories, load_error) = match load_history(&dir) {
            Ok(history) => (history, None),
            Err(error) => (
                BTreeMap::new(),
                Some(format!("Could not load agent history: {error}")),
            ),
        };
        let entries = histories
            .into_iter()
            .map(|(path, histories)| {
                let entries = histories
                    .into_iter()
                    .map(|(id, mut history)| {
                        finish_messages(&mut history, "interrupted");
                        (
                            id,
                            Session {
                                history,
                                ..Session::default()
                            },
                        )
                    })
                    .collect();
                (path, entries)
            })
            .collect();
        Self {
            sessions: Arc::new(Mutex::new(Sessions {
                dir,
                entries,
                load_error,
            })),
            change: Arc::new(change),
        }
    }

    pub fn activity(&self, path: &str, active: bool, selected: Option<&str>) -> WorktreeActivity {
        let sessions = self.sessions.lock().unwrap();
        let mut result = WorktreeActivity::default();
        if let Some(error) = &sessions.load_error {
            if active {
                result.session = json!({"id":DEFAULT,"title":"Conversation","running":false,"messages":[],"queued":[],"error":error});
            }
            return result;
        }
        let Some(entries) = sessions.entries.get(Path::new(path)) else {
            return result;
        };
        let current = selected.or_else(|| {
            entries
                .get_key_value(DEFAULT)
                .or_else(|| entries.first_key_value())
                .map(|(id, _)| id.as_str())
        });
        for (id, session) in entries {
            result.running |= session.running || session.forking;
            if let Some(preview) = session.preview() {
                result.inbox.push(json!({"path":path,"conversation":id,"failed":session.error.is_some(),"preview":preview}));
            }
            if active {
                result.conversations.push(session.summary(id));
                if Some(id.as_str()) == current {
                    result.session = session.snapshot(id);
                }
            }
        }
        result
    }

    pub fn create(&self, path: &str) -> Result<String, String> {
        let key = Key::new(path, &identifier())?;
        self.insert(&key, Session::default())?;
        Ok(key.id)
    }

    fn insert(&self, key: &Key, session: Session) -> Result<(), String> {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.check()?;
        sessions
            .entries
            .entry(key.path.clone())
            .or_default()
            .insert(key.id.clone(), session);
        if let Err(error) = sessions.save() {
            sessions.entries.get_mut(&key.path).unwrap().remove(&key.id);
            return Err(error);
        }
        drop(sessions);
        (self.change)(&key.path);
        Ok(())
    }

    pub fn fork(&self, path: &str, conversation: &str) -> Result<String, String> {
        let source = Key::new(path, conversation)?;
        let key = Key::new(path, &identifier())?;
        // Reserve the source until Codex has copied its durable history.
        let mut history = {
            let mut sessions = self.sessions.lock().unwrap();
            sessions.check()?;
            let session = sessions.get_mut(&source)?;
            if session.running || session.forking {
                return Err("Wait for this turn to finish before forking.".into());
            }
            if session.history.thread_id.is_none() || session.history.messages.is_empty() {
                return Err("Send a message before forking this conversation.".into());
            }
            let mut history = session.history.clone();
            history.title = format!("Fork of {}", session.title());
            session.forking = true;
            history
        };
        (self.change)(&source.path);
        let result = (|| {
            let (mut server, sender, events) = Server::spawn(&key.path)?;
            server.listen(&events, "initialize", protocol::initialize())?;
            server.initialized()?;
            let mut params = thread_params(&key.path);
            params["threadId"] = json!(history.thread_id);
            params["excludeTurns"] = json!(true);
            params["deferGoalContinuation"] = json!(true);
            let result = server.listen(&events, "thread/fork", params)?;
            let id = thread_id(&result)?;
            history.thread_id = Some(id.clone());
            self.insert(
                &key,
                Session {
                    history,
                    worker: Some(sender),
                    ..Session::default()
                },
            )?;
            self.launch(key.clone(), server, events, Some(id));
            Ok(key.id)
        })();
        self.sessions.lock().unwrap().get_mut(&source)?.forking = false;
        (self.change)(&source.path);
        result
    }

    pub fn send(
        &self,
        path: &str,
        conversation: &str,
        submission: Submission,
    ) -> Result<(), String> {
        let Submission {
            prompt,
            model,
            effort,
            steer,
        } = submission;
        let key = Key::new(path, conversation)?;
        if prompt.trim().is_empty() {
            return Err("Enter a message first.".into());
        }
        let prompt = Prompt {
            id: identifier(),
            text: prompt,
            model,
            effort,
        };
        let mut sessions = self.sessions.lock().unwrap();
        sessions.check()?;
        if conversation == DEFAULT {
            let entries = sessions.entries.entry(key.path.clone()).or_default();
            entries.entry(DEFAULT.into()).or_default();
        }
        let session = sessions.get_mut(&key)?;
        if session.forking {
            return Err("Wait for the conversation to finish forking.".into());
        }
        if session.stopping {
            return Err("Wait for Codex to stop before sending a message.".into());
        }
        if steer && session.running {
            let worker = session
                .worker
                .clone()
                .ok_or("Codex is not ready to steer yet.")?;
            let turn = session
                .turn
                .clone()
                .ok_or("Wait for the turn to start before steering.")?;
            drop(sessions);
            return request_action(&worker, |reply| Event::Steer(turn, prompt, reply));
        }
        if session.worker.is_none() {
            let (server, sender, events) = Server::spawn(&key.path)?;
            session.worker = Some(sender);
            self.launch(key.clone(), server, events, None);
        }
        session
            .worker
            .as_ref()
            .unwrap()
            .send(Event::Wake)
            .map_err(|_| "Codex disconnected.".to_owned())?;
        session.queue.push_back(prompt);
        session.running = true;
        session.error = None;
        drop(sessions);
        (self.change)(&key.path);
        Ok(())
    }

    pub fn stop(&self, path: &str, conversation: &str) -> Result<(), String> {
        let key = Key::new(path, conversation)?;
        let worker = {
            let mut sessions = self.sessions.lock().unwrap();
            let session = sessions.get_mut(&key)?;
            if !session.running || session.stopping {
                return Ok(());
            }
            let worker = session
                .worker
                .clone()
                .ok_or("This conversation is being forked.")?;
            session.stopping = true;
            worker
        };
        (self.change)(&key.path);
        let result = request_action(&worker, Event::Stop);
        if result.is_err() {
            self.sessions.lock().unwrap().get_mut(&key)?.stopping = false;
            (self.change)(&key.path);
        }
        result
    }

    pub fn remove_queued(&self, path: &str, conversation: &str, id: &str) -> Result<(), String> {
        let key = Key::new(path, conversation)?;
        let mut sessions = self.sessions.lock().unwrap();
        sessions.get_mut(&key)?.queue.retain(|p| p.id != id);
        drop(sessions);
        (self.change)(&key.path);
        Ok(())
    }

    fn launch(
        &self,
        key: Key,
        server: Server,
        events: mpsc::Receiver<Event>,
        thread_id: Option<String>,
    ) {
        let mut worker = Worker {
            key,
            sessions: Arc::downgrade(&self.sessions),
            change: self.change.clone(),
            server,
            events,
            pending: VecDeque::new(),
            thread_id,
            turn: None,
            stop_deadline: None,
        };
        thread::spawn(move || {
            if let Err(error) = worker.run() {
                worker.update(true, |session| {
                    let was_running = session.running;
                    session.running = false;
                    session.stopping = false;
                    session.turn = None;
                    session.worker = None;
                    finish_messages(&mut session.history, "interrupted");
                    if was_running {
                        session.error = Some(error);
                    }
                });
            }
        });
    }
}

fn request_action(
    worker: &mpsc::Sender<Event>,
    event: impl FnOnce(mpsc::Sender<Result<(), String>>) -> Event,
) -> Result<(), String> {
    let (send, receive) = mpsc::channel();
    worker
        .send(event(send))
        .map_err(|_| "Codex disconnected.".to_owned())?;
    receive
        .recv_timeout(REQUEST_TIMEOUT)
        .map_err(|_| "Codex did not respond in time.".to_owned())?
}

#[derive(Clone)]
struct Key {
    path: PathBuf,
    id: String,
}

impl Key {
    fn new(path: &str, id: &str) -> Result<Self, String> {
        let path = Path::new(path);
        if !path.is_absolute() || !path.is_dir() {
            return Err("The worktree directory is unavailable.".into());
        }
        let path = path
            .canonicalize()
            .map_err(|error| format!("Could not open worktree: {error}"))?;
        Ok(Self {
            path,
            id: id.into(),
        })
    }
}

fn identifier() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        stamp(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

fn load_history(dir: &Path) -> Result<Histories, Box<dyn std::error::Error>> {
    match fs::read(dir.join(HISTORY)) {
        Ok(bytes) => return Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let old: BTreeMap<PathBuf, History> = match fs::read(dir.join("agent-history.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error.into()),
    };
    Ok(old
        .into_iter()
        .map(|(path, history)| (path, BTreeMap::from([(DEFAULT.into(), history)])))
        .collect())
}

impl Sessions {
    fn check(&self) -> Result<(), String> {
        self.load_error.clone().map_or(Ok(()), Err)
    }

    fn get_mut(&mut self, key: &Key) -> Result<&mut Session, String> {
        self.entries
            .get_mut(&key.path)
            .and_then(|entries| entries.get_mut(&key.id))
            .ok_or_else(|| "Conversation unavailable.".into())
    }

    fn save(&self) -> Result<(), String> {
        let history: BTreeMap<_, BTreeMap<_, _>> = self
            .entries
            .iter()
            .map(|(path, sessions)| {
                (
                    path,
                    sessions
                        .iter()
                        .map(|(id, session)| (id, &session.history))
                        .collect(),
                )
            })
            .collect();
        let temporary = self.dir.join(format!("conversations-{}.tmp", identifier()));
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
                fs::rename(&temporary, self.dir.join(HISTORY))?;
                Ok(())
            })();
            if result.is_err() {
                let _ = fs::remove_file(temporary);
            }
            result
        })();
        result.map_err(|error| format!("Could not save agent history: {error}"))
    }
}

struct Worker {
    key: Key,
    sessions: Weak<Mutex<Sessions>>,
    change: Change,
    server: Server,
    events: mpsc::Receiver<Event>,
    pending: VecDeque<Event>,
    thread_id: Option<String>,
    turn: Option<String>,
    stop_deadline: Option<Instant>,
}

impl Worker {
    fn run(&mut self) -> Result<(), String> {
        if self.thread_id.is_none() {
            self.request("initialize", protocol::initialize())?;
            self.server.initialized()?;
        }
        loop {
            if self.sessions.strong_count() == 0 {
                return Ok(());
            }
            if self
                .stop_deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err("Codex did not finish interrupting the turn.".into());
            }
            let event = match self.pending.pop_front() {
                Some(event) => event,
                None => match self.events.recv_timeout(Duration::from_millis(100)) {
                    Ok(event) => event,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => Event::Closed,
                },
            };
            match event {
                Event::Wake if self.turn.is_none() => self.next_turn()?,
                Event::Wake => {}
                Event::Line(event) => self.record(event)?,
                Event::Stop(reply) => {
                    let result = self.stop();
                    let _ = reply.send(result);
                }
                Event::Steer(expected, prompt, reply) => {
                    let result = self.steer(&expected, prompt);
                    let _ = reply.send(result);
                }
                Event::Shutdown(reply) => {
                    self.server.terminate();
                    let _ = reply.send(());
                    return Ok(());
                }
                Event::Closed => return Err("Codex disconnected.".into()),
            }
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.server.call(&self.events, method, params, |event| {
            self.pending.push_back(event)
        })
    }

    fn update<T>(&self, persist: bool, update: impl FnOnce(&mut Session) -> T) -> Option<T> {
        let sessions = self.sessions.upgrade()?;
        let mut sessions = sessions.lock().unwrap();
        let result = update(sessions.get_mut(&self.key).ok()?);
        if persist && let Err(error) = sessions.save() {
            sessions.get_mut(&self.key).ok()?.error = Some(error);
        }
        drop(sessions);
        (self.change)(&self.key.path);
        Some(result)
    }

    fn next_turn(&mut self) -> Result<(), String> {
        let prompt = self
            .update(false, |session| {
                if !session.running {
                    return None;
                }
                if session.stopping || session.queue.is_empty() {
                    session.running = false;
                    session.stopping = false;
                    return None;
                }
                session.queue.pop_front()
            })
            .flatten();
        let Some(prompt) = prompt else {
            return Ok(());
        };
        let result = self.start(&prompt);
        match result {
            Ok(turn) => {
                self.turn = Some(turn.clone());
                self.update(true, |session| {
                    session.turn = Some(turn);
                    session.history.messages.push(Message::user(prompt));
                });
            }
            Err(error) => {
                self.update(false, |session| session.queue.push_front(prompt));
                // A failed request may have timed out after starting a turn. Reconnect
                // instead of reusing a server with uncertain turn state.
                return Err(error);
            }
        }
        Ok(())
    }

    fn start(&mut self, prompt: &Prompt) -> Result<String, String> {
        if self.thread_id.is_none() {
            let previous = self
                .update(false, |session| session.history.thread_id.clone())
                .flatten();
            let mut params = thread_params(&self.key.path);
            let method = if let Some(id) = previous {
                params["threadId"] = json!(id);
                params["excludeTurns"] = json!(true);
                "thread/resume"
            } else {
                "thread/start"
            };
            let id = thread_id(&self.request(method, params)?)?;
            self.update(true, |session| session.history.thread_id = Some(id.clone()));
            self.thread_id = Some(id);
        }
        let mut params = json!({
            "threadId":self.thread_id, "input":prompt.input(), "clientUserMessageId":prompt.id,
        });
        if !prompt.model.is_empty() {
            params["model"] = json!(prompt.model);
        }
        if !prompt.effort.is_empty() {
            params["effort"] = json!(prompt.effort);
        }
        let response = self.request("turn/start", params)?;
        response["turn"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Codex returned a turn without an ID.".into())
    }

    fn steer(&mut self, expected: &str, prompt: Prompt) -> Result<(), String> {
        if self.turn.as_deref() != Some(expected) {
            return Err("That turn has ended. Send the message to start a new turn.".into());
        }
        self.request(
            "turn/steer",
            json!({
                "threadId":self.thread_id, "expectedTurnId":expected, "input":prompt.input(),
                "clientUserMessageId":prompt.id,
            }),
        )?;
        self.update(true, |session| {
            session.history.messages.push(Message::user(prompt))
        });
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        // Completion clears the stop flag. A delayed request must not interrupt a later turn.
        if let Some(turn) = &self.turn
            && self.update(false, |session| session.stopping) == Some(true)
        {
            self.request(
                "turn/interrupt",
                json!({"threadId":self.thread_id,"turnId":turn}),
            )?;
            self.stop_deadline = Some(Instant::now() + Duration::from_secs(5));
        }
        Ok(())
    }

    fn record(&mut self, event: Value) -> Result<(), String> {
        if event.get("method").is_some() && event.get("id").is_some() {
            return self.server.reject(&event["id"]);
        }
        let params = &event["params"];
        if self.turn.is_none() || params["threadId"].as_str() != self.thread_id.as_deref() {
            return Ok(());
        }
        if event["method"] == "turn/completed"
            && params["turn"]["id"].as_str() == self.turn.as_deref()
        {
            self.turn = None;
            self.stop_deadline = None;
            self.update(true, |session| {
                let status = params["turn"]["status"].as_str().unwrap_or("failed");
                finish_messages(&mut session.history, status);
                session.turn = None;
                if session.stopping || status != "completed" || session.queue.is_empty() {
                    session.running = false;
                }
                session.stopping = false;
                if status == "failed" {
                    session.error = Some(
                        params["turn"]["error"]["message"]
                            .as_str()
                            .unwrap_or("Codex turn failed.")
                            .into(),
                    );
                }
            });
            return self.next_turn();
        }
        if params["turnId"].as_str() != self.turn.as_deref() {
            return Ok(());
        }
        match event["method"].as_str() {
            Some(method @ ("item/started" | "item/completed")) => {
                let completed = method == "item/completed";
                if let Some(message) = item_message(&params["item"], completed) {
                    self.update(completed, |session| upsert(&mut session.history, message));
                }
            }
            Some(
                method @ ("item/agentMessage/delta"
                | "item/plan/delta"
                | "item/commandExecution/outputDelta"),
            ) => {
                if let (Some(id), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                {
                    self.update(false, |session| {
                        append_delta(&mut session.history, method, id, delta)
                    });
                }
            }
            Some("item/mcpToolCall/progress") => {
                if let (Some(id), Some(text)) =
                    (params["itemId"].as_str(), params["message"].as_str())
                {
                    self.update(false, |session| {
                        append_delta(&mut session.history, "progress", id, text)
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn thread_params(path: &Path) -> Value {
    json!({"cwd":path,"approvalPolicy":"never","sandbox":"workspace-write"})
}

fn thread_id(result: &Value) -> Result<String, String> {
    result["thread"]["id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "Codex returned a thread without an ID.".into())
}

fn finish_messages(history: &mut History, status: &str) {
    for message in history
        .messages
        .iter_mut()
        .filter(|message| message.status == "inProgress")
    {
        message.status = status.into();
    }
}

fn item_message(item: &Value, completed: bool) -> Option<Message> {
    let kind = item["type"].as_str()?;
    let field = |key: &str| item[key].as_str().unwrap_or_default();
    let text = match kind {
        "agentMessage" | "plan" => field("text").into(),
        "reasoning" if completed => String::new(),
        "commandExecution" => field("command").into(),
        "fileChange" => item["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|change| change["path"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        "mcpToolCall" => format!("{} · {}", field("server"), field("tool")),
        "dynamicToolCall" => field("tool").into(),
        "collabAgentToolCall" => field("tool").into(),
        "subAgentActivity" => field("agentPath").into(),
        "webSearch" => field("query").into(),
        "imageView" => field("path").into(),
        "imageGeneration" => "Generate image".into(),
        _ => return None,
    };
    let details = match kind {
        // Display only the summary supplied by Codex. Some models omit it.
        "reasoning" => {
            let summary = item["summary"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n\n");
            if summary.trim().is_empty() {
                return None;
            }
            summary
        }
        "commandExecution" => field("aggregatedOutput").into(),
        "mcpToolCall" => item["error"]["message"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| text_content(&item["result"]["content"])),
        "dynamicToolCall" => text_content(&item["contentItems"]),
        "collabAgentToolCall" => item["agentsStates"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, state)| {
                let status = state["status"].as_str().unwrap_or_default();
                let message = state["message"].as_str().unwrap_or_default();
                format!("{id} {status} {message}").trim_end().to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n"),
        "subAgentActivity" => field("kind").into(),
        _ => String::new(),
    };
    Some(Message {
        role: if kind == "agentMessage" {
            "assistant"
        } else {
            "tool"
        }
        .into(),
        text,
        id: item["id"].as_str()?.into(),
        kind: kind.into(),
        status: if completed {
            item["status"]
                .as_str()
                .filter(|status| *status != "inProgress")
                .unwrap_or("completed")
        } else {
            "inProgress"
        }
        .into(),
        details: tail(&details).into(),
    })
}

fn text_content(content: &Value) -> String {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn upsert(history: &mut History, mut message: Message) {
    if let Some(existing) = history
        .messages
        .iter_mut()
        .rev()
        .find(|m| m.id == message.id)
    {
        if message.text.is_empty() {
            message.text = std::mem::take(&mut existing.text);
        }
        if message.details.is_empty() {
            message.details = std::mem::take(&mut existing.details);
        }
        *existing = message;
    } else {
        history.messages.push(message);
    }
}

fn append_delta(history: &mut History, method: &str, id: &str, delta: &str) {
    if let Some(item) = history.messages.iter_mut().rev().find(|m| m.id == id) {
        if matches!(method, "item/agentMessage/delta" | "item/plan/delta") {
            item.text.push_str(delta);
        } else {
            if method == "progress" && !item.details.is_empty() {
                item.details.push('\n');
            }
            item.details.push_str(delta);
            item.details = tail(&item.details).into();
        }
    } else if matches!(method, "item/agentMessage/delta" | "item/plan/delta") {
        let kind = if method == "item/agentMessage/delta" {
            "agentMessage"
        } else {
            "plan"
        };
        if let Some(message) = item_message(&json!({"id":id,"type":kind,"text":delta}), false) {
            history.messages.push(message);
        }
    }
}

fn tail(output: &str) -> &str {
    const LIMIT: usize = 16_384;
    &output[output.ceil_char_boundary(output.len().saturating_sub(LIMIT))..]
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
    let (mut server, _sender, events) = Server::spawn(Path::new(&path))?;
    server.listen(&events, "initialize", protocol::initialize())?;
    server.initialized()?;
    let config = server.listen(&events, "config/read", json!({"cwd":path}))?;
    let catalog = server.listen(&events, "model/list", json!({}))?;
    choices(&config["config"], &catalog)
}

#[cfg(test)]
mod tests;
