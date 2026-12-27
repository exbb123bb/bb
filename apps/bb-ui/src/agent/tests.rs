use super::*;
use std::process::Command;

fn wait_for(agents: &Agents, key: &Key, predicate: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let session = agents
            .activity(key.path.to_str().unwrap(), true, Some(&key.id))
            .session;
        if predicate(&session) {
            return session;
        }
        assert!(Instant::now() < deadline, "Timed out: {session}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn send(agents: &Agents, key: &Key, text: &str, steer: bool) {
    agents
        .send(
            key.path.to_str().unwrap(),
            &key.id,
            Submission {
                prompt: text.into(),
                model: "sample".into(),
                effort: "high".into(),
                steer,
            },
        )
        .unwrap();
}

#[test]
fn persistent_server_streams_steers_runs_queue_and_interrupts_without_exiting() {
    let dir = std::env::temp_dir().join(identifier());
    fs::create_dir_all(&dir).unwrap();
    let agents = Agents::new(dir.clone(), |_| {});
    let key = Key::new(dir.to_str().unwrap(), DEFAULT).unwrap();
    let mut command = Command::new("/bin/sh");
    command.args(["-c", r#"
        starts=0
        while IFS= read -r line; do
            request=$(printf '%s\n' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\),.*/\1/p')
            case "$line" in
                *'"method":"initialize"'*)
                    printf '{"id":%s,"result":{}}\n' "$request" ;;
                *'"method":"thread/start"'*)
                    case "$line" in *'"approvalPolicy":"never"'*'"sandbox":"workspace-write"'*) ;; *) exit 1 ;; esac
                    [ "$starts" = 0 ] || exit 1
                    printf '{"id":%s,"result":{"thread":{"id":"fixture"}}}\n' "$request" ;;
                *'"method":"turn/start"'*)
                    case "$line" in *'"effort":"high"'*'"model":"sample"'*) ;; *) exit 1 ;; esac
                    starts=$((starts + 1))
                    printf '{"id":%s,"result":{"turn":{"id":"turn%s"}}}\n' "$request" "$starts"
                    if [ "$starts" = 1 ]; then
                        echo '{"method":"item/started","params":{"threadId":"fixture","turnId":"turn1","item":{"id":"cmd","type":"commandExecution","command":"pwd"}}}'
                        echo '{"method":"item/commandExecution/outputDelta","params":{"threadId":"fixture","turnId":"turn1","itemId":"cmd","delta":"/test/worktree"}}'
                        echo '{"method":"item/agentMessage/delta","params":{"threadId":"fixture","turnId":"turn1","itemId":"reply","delta":"Par"}}'
                    fi
                    if [ "$starts" = 3 ]; then
                        echo '{"method":"turn/completed","params":{"threadId":"fixture","turn":{"id":"turn3","status":"completed"}}}'
                    fi ;;
                *'"method":"turn/steer"'*)
                    case "$line" in *'"expectedTurnId":"turn1"'*'"text":"Steer"'*) ;; *) exit 1 ;; esac
                    printf '{"id":%s,"result":{"turnId":"turn1"}}\n' "$request"
                    echo '{"method":"item/completed","params":{"threadId":"fixture","turnId":"turn1","item":{"id":"reply","type":"agentMessage","text":"Partial became final."}}}'
                    echo '{"method":"item/completed","params":{"threadId":"fixture","turnId":"turn1","item":{"id":"collab","type":"collabAgentToolCall","tool":"spawnAgent","agentsStates":{"child1":{"status":"completed","message":"Done"}}}}}'
                    echo '{"method":"turn/completed","params":{"threadId":"fixture","turn":{"id":"turn1","status":"completed"}}}' ;;
                *'"method":"turn/interrupt"'*)
                    case "$line" in *'"turnId":"turn2"'*) ;; *) exit 1 ;; esac
                    printf '{"id":%s,"result":{}}\n' "$request"
                    echo '{"method":"turn/completed","params":{"threadId":"fixture","turn":{"id":"turn2","status":"interrupted"}}}' ;;
            esac
        done
    "#]);
    let (server, sender, events) = Server::spawn_with(&mut command).unwrap();
    agents
        .insert(
            &key,
            Session {
                worker: Some(sender),
                ..Session::default()
            },
        )
        .unwrap();
    agents.launch(key.clone(), server, events, None);

    send(&agents, &key, "First", false);
    let partial = wait_for(&agents, &key, |s| s["messages"][2]["text"] == "Par");
    assert_eq!(partial["messages"][1]["details"], "/test/worktree");
    assert_eq!(partial["running"], true);

    send(&agents, &key, "Queued", false);
    send(&agents, &key, "Removed", false);
    let queued = wait_for(&agents, &key, |s| s["queued"][1]["text"] == "Removed");
    agents
        .remove_queued(
            key.path.to_str().unwrap(),
            &key.id,
            queued["queued"][1]["id"].as_str().unwrap(),
        )
        .unwrap();
    send(&agents, &key, "Steer", true);
    let second = wait_for(&agents, &key, |s| s["messages"][5]["text"] == "Queued");
    assert_eq!(second["messages"][2]["text"], "Partial became final.");
    assert_eq!(second["messages"][3]["text"], "Steer");
    assert_eq!(second["messages"][4]["details"], "child1 completed Done");
    assert_eq!(second["queued"], json!([]));
    agents.stop(key.path.to_str().unwrap(), &key.id).unwrap();
    wait_for(&agents, &key, |s| s["running"] == false);
    send(&agents, &key, "After stop", false);
    let third = wait_for(&agents, &key, |s| {
        s["running"] == false && s["messages"][6]["text"] == "After stop"
    });
    assert_eq!(third["error"], Value::Null);
    agents.shutdown();

    let reopened = Agents::new(dir.clone(), |_| {});
    let restored = reopened
        .activity(key.path.to_str().unwrap(), true, Some(&key.id))
        .session;
    assert_eq!(restored["messages"], third["messages"]);
    assert_eq!(restored["canFork"], true);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_history_keeps_resume_id_and_isolated_new_conversations() {
    let dir = std::env::temp_dir().join(identifier());
    fs::create_dir_all(&dir).unwrap();
    let path = dir.canonicalize().unwrap();
    fs::write(dir.join("agent-history.json"), json!({path.to_str().unwrap(): {
        "thread_id":"old-thread", "messages":[{"role":"user","text":"Hello"},{"role":"assistant","text":"Ready"}],
    }}).to_string()).unwrap();
    let agents = Agents::new(dir.clone(), |_| {});
    let key = Key::new(path.to_str().unwrap(), DEFAULT).unwrap();
    let new = agents.create(path.to_str().unwrap()).unwrap();
    drop(agents);
    let reopened = Agents::new(dir.clone(), |_| {});
    let default = reopened.activity(path.to_str().unwrap(), true, None);
    assert_eq!(default.session["messages"][1]["text"], "Ready");
    assert_eq!(default.inbox[0]["preview"], "Ready");
    assert_eq!(default.conversations.len(), 2);
    assert_eq!(
        reopened
            .sessions
            .lock()
            .unwrap()
            .get_mut(&key)
            .unwrap()
            .history
            .thread_id
            .as_deref(),
        Some("old-thread")
    );
    let other = reopened.activity(path.to_str().unwrap(), true, Some(&new));
    assert_eq!(other.session["messages"], json!([]));
    assert_eq!(other.inbox.len(), 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn configured_defaults_override_catalog_defaults_and_hidden_models_stay_hidden() {
    let config = json!({"model":"custom","model_reasoning_effort":"medium"});
    let catalog = json!({"data":[
        {"model":"internal","displayName":"Hidden","hidden":true,"isDefault":false,"supportedReasoningEfforts":[]},
        {"model":"sample","displayName":"Sample","isDefault":true,"hidden":false,
          "defaultReasoningEffort":"low","supportedReasoningEfforts":[{"reasoningEffort":"low","description":"Quick"}]},
    ]});
    let choices = choices(&config, &catalog).unwrap();
    assert_eq!(choices["model"], "custom");
    assert_eq!(choices["effort"], "medium");
    assert_eq!(choices["models"].as_array().unwrap().len(), 1);
    assert_eq!(
        choices["models"][0]["supported_reasoning_levels"][0]["effort"],
        "low"
    );
}

#[test]
fn reasoning_shows_only_completed_public_summaries() {
    let mut item = json!({"id":"r","type":"reasoning","content":["private"],"summary":[]});
    assert!(item_message(&item, true).is_none());
    item["summary"] = json!(["Examined the files.", "Checked the build."]);
    assert!(item_message(&item, false).is_none());
    let message = item_message(&item, true).unwrap();
    assert_eq!(message.details, "Examined the files.\n\nChecked the build.");
    assert!(!json!(message).to_string().contains("private"));
}
