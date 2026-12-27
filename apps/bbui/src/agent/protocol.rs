use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

pub(super) enum Event {
    Wake,
    Shutdown(Sender<()>),
    Stop(Sender<Result<(), String>>),
    Steer(String, super::Prompt, Sender<Result<(), String>>),
    Line(Value),
    Closed,
}

pub(super) struct Server {
    child: Child,
    input: ChildStdin,
    next_id: u64,
}

impl Server {
    pub(super) fn spawn(path: &Path) -> Result<(Self, Sender<Event>, Receiver<Event>), String> {
        Self::spawn_with(Command::new("codex").arg("app-server").current_dir(path))
    }

    pub(super) fn spawn_with(
        command: &mut Command,
    ) -> Result<(Self, Sender<Event>, Receiver<Event>), String> {
        let mut child = command
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("Could not start Codex: {error}"))?;
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, receiver) = mpsc::channel();
        let reader = sender.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str(&line)
                    && reader.send(Event::Line(value)).is_err()
                {
                    return;
                }
            }
            let _ = reader.send(Event::Closed);
        });
        Ok((
            Self {
                child,
                input,
                next_id: 0,
            },
            sender,
            receiver,
        ))
    }

    pub(super) fn request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.next_id += 1;
        self.write(&json!({"id":self.next_id,"method":method,"params":params}))?;
        Ok(self.next_id)
    }

    pub(super) fn initialized(&mut self) -> Result<(), String> {
        self.write(&json!({"method":"initialized"}))
    }

    pub(super) fn reject(&mut self, id: &Value) -> Result<(), String> {
        self.write(&json!({"id":id,"error":{"code":-32601,"message":"This request is unsupported in bbui."}}))
    }

    fn write(&mut self, message: &Value) -> Result<(), String> {
        writeln!(self.input, "{message}")
            .map_err(|error| format!("Could not send request to Codex: {error}"))
    }

    pub(super) fn call(
        &mut self,
        receiver: &Receiver<Event>,
        method: &str,
        params: Value,
        mut defer: impl FnMut(Event),
    ) -> Result<Value, String> {
        let id = self.request(method, params)?;
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let event =
                match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(event) => event,
                    Err(mpsc::RecvTimeoutError::Disconnected) => Event::Closed,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        defer(Event::Closed);
                        return Err(format!("Codex {method} timed out."));
                    }
                };
            match event {
                Event::Line(message)
                    if message.get("method").is_some() && message.get("id").is_some() =>
                {
                    self.reject(&message["id"])?;
                }
                Event::Line(message) if message["id"].as_u64() == Some(id) => {
                    return response(method, message);
                }
                Event::Shutdown(reply) => {
                    self.terminate();
                    let _ = reply.send(());
                    defer(Event::Closed);
                    return Err("bbui is closing.".into());
                }
                Event::Closed => {
                    defer(Event::Closed);
                    return Err(format!("Codex disconnected during {method}."));
                }
                event => defer(event),
            }
        }
    }

    pub(super) fn listen(
        &mut self,
        receiver: &Receiver<Event>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.call(receiver, method, params, |_| {})
    }
}

fn response(method: &str, mut message: Value) -> Result<Value, String> {
    if let Some(result) = message.get_mut("result") {
        return Ok(result.take());
    }
    let reason = message["error"]["message"]
        .as_str()
        .unwrap_or("Invalid response");
    Err(format!("Codex {method} failed: {reason}"))
}

pub(super) fn initialize() -> Value {
    json!({
        "clientInfo":{"name":"bbui","version":env!("CARGO_PKG_VERSION")},
        "capabilities":{"experimentalApi":true},
    })
}

impl Server {
    pub(super) fn terminate(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            // The subprocess group includes descendants started by this server.
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
        }
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.terminate();
    }
}
