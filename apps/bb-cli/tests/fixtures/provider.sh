#!/bin/bash
runner="${0##*/}"
trap 'kill $sleep_pid 2>/dev/null; exit 143' TERM INT

json_escape() {
  esc_out="$1"
  esc_out="${esc_out//\\/\\\\}"
  esc_out="${esc_out//\"/\\\"}"
}

if [ -n "$ARGV_PATH" ]; then
  {
    printf '['
    sep=''
    for a in "$@"; do
      s="$a"
      s="${s//\\/\\\\}"
      s="${s//\"/\\\"}"
      s="${s//$'\n'/\\n}"
      s="${s//$'\r'/\\r}"
      s="${s//$'\t'/\\t}"
      printf '%s"%s"' "$sep" "$s"
      sep=','
    done
    printf ']'
  } > "$ARGV_PATH"
fi

last_arg=''
prev_arg=''
has_help=0
has_acp=0
has_fork=0
has_resume=0
has_fork_session=0
resume_flag_val=''
next_is_resume=0
for a in "$@"; do
  if [ "$next_is_resume" = 1 ]; then
    resume_flag_val="$a"
    next_is_resume=0
  fi
  case "$a" in
    --help) has_help=1 ;;
    acp) has_acp=1 ;;
    fork) has_fork=1 ;;
    resume) has_resume=1 ;;
    --fork-session) has_fork_session=1 ;;
    --resume) next_is_resume=1 ;;
  esac
  prev_arg="$last_arg"
  last_arg="$a"
done

case "$last_arg" in
  "Address the following"*)
    if [ -n "$INTERACTIVE_PID_PATH" ]; then
      printf '%s' "$$" > "$INTERACTIVE_PID_PATH"
      exec sleep 5
    fi
    if [ -n "$DECIDE_CLI" ] && [ -n "$DECIDE_KEY" ]; then
      "$DECIDE_CLI" findings update "$DECIDE_KEY" --mark fixed >/dev/null
    fi
    if [ -n "$FAIL" ]; then exit 1; fi
    exit 0
    ;;
esac

if [ "$has_help" = 1 ]; then
  if [ -n "$RUN_LOG" ]; then printf '%s\n' '--output-schema --fork-session'; fi
  exit 0
fi

if [ "$has_acp" = 1 ]; then
  if [ "$FAIL" = "acp" ]; then exit 1; fi
  if [ -z "$RUN_LOG" ]; then exit 0; fi
  exec python3 "${0%/*}/fake-acp.py"
fi

wait_ms() {
  ms="$1"
  if [ -n "$ms" ] && [ "$ms" != "0" ]; then
    secs=$((ms / 1000)).$(printf '%03d' $((ms % 1000)))
    sleep "$secs" </dev/null >/dev/null 2>&1 &
    sleep_pid=$!
    wait "$sleep_pid"
  fi
}

IFS= read -r -d '' input || true

case "$input" in
  *"Address the following"*)
    if [ "$FAIL" = "exit" ]; then
      if [ -n "$PROMPT_PATH" ]; then printf '%s' "$input" > "$PROMPT_PATH"; fi
      exit 1
    fi
    if [ -n "$RELEASE_PATH" ]; then
      if [ -n "$PROMPT_PATH" ]; then printf '%s' "$input" > "$PROMPT_PATH"; fi
      n=0
      while [ ! -e "$RELEASE_PATH" ]; do
        sleep 0.01 </dev/null >/dev/null 2>&1 &
        sleep_pid=$!
        wait "$sleep_pid"
        n=$((n + 1))
        if [ "$n" -ge 3000 ]; then exit 2; fi
      done
    elif [ -n "$WAIT" ] && [ "$WAIT" != "0" ]; then
      secs=$((WAIT / 1000)).$(printf '%03d' $((WAIT % 1000)))
      sleep "$secs" </dev/null >/dev/null 2>&1 &
      sleep_pid=$!
      if [ -n "$PROMPT_PATH" ]; then printf '%s' "$input" > "$PROMPT_PATH"; fi
      wait "$sleep_pid"
    elif [ -n "$PROMPT_PATH" ]; then
      printf '%s' "$input" > "$PROMPT_PATH"
    fi
    case "$runner" in
      claude) printf '{"structured_output":%s}\n' "$REPORT" ;;
      agy) printf '{"event":"result","result":{"status":"SUCCESS","structured_output":%s}}\n' "$REPORT" ;;
      codex) printf '%s\n' "$REPORT" ;;
    esac
    exit 0
    ;;
esac

is_warmup=0
case "$input" in
  "Build a concise factual map"*) is_warmup=1 ;;
esac

role="one"
case "$input" in
  two*) role="two" ;;
esac

prev_id="null"
case "$input" in
  *"Previous findings: "*)
    pf="${input#*Previous findings: }"
    if [[ "$pf" =~ id\\?\"?:\\?\"([0-9a-f]{8}) ]]; then
      prev_id="\"${BASH_REMATCH[1]}\""
    fi
    ;;
esac

make_response() {
  if [ "$is_warmup" = 1 ]; then
    resp_out='{"summary":"map"}'
  else
    json_escape "${TITLE:-$1}"
    resp_out='{"comments":[{"id":'"$prev_id"',"title":"'"$esc_out"'","kind":"bug","severity":"major","file":"example.js","line":1,"sections":{"cause":"a","effect":"b"},"suggestion":null}]}'
  fi
}

if [ -n "$RUN_LOG" ]; then
  case "$input" in
    *"bb diff --base"*) ;;
    *) exit 2 ;;
  esac
  case "$input" in
    *"+1 | const x=1"*) exit 2 ;;
  esac
  if [ "$has_fork" = 1 ] || [ "$has_resume" = 1 ]; then
    parent="$prev_arg"
  else
    parent="$resume_flag_val"
  fi
  if [ "$is_warmup" = 1 ]; then
    sid="parent"
    method="warm"
  else
    sid="$role-$$"
    if [ "$has_fork" = 1 ] || [ "$has_fork_session" = 1 ]; then
      method="fork"
    elif [ "$has_resume" = 1 ]; then
      method="resume"
    else
      method="cold"
    fi
  fi
  if [ -n "$parent" ]; then
    json_escape "$parent"
    printf '{"method":"%s","sessionId":"%s","parent":"%s"}\n' "$method" "$sid" "$esc_out" >> "$RUN_LOG"
  else
    printf '{"method":"%s","sessionId":"%s"}\n' "$method" "$sid" >> "$RUN_LOG"
  fi
  if [ "$is_warmup" = 1 ] && [ "$FAIL" = "warm" ]; then exit 3; fi
  if [ "$has_fork" = 1 ] && [ "$role" = "two" ] && [ "$FAIL" = "fork" ]; then exit 3; fi
  make_response "$role"
  if [ "$runner" = "claude" ]; then
    printf '{"session_id":"%s","structured_output":%s,"usage":{"input_tokens":15,"cache_read_input_tokens":5,"output_tokens":4}}\n' "$sid" "$resp_out"
  else
    json_escape "$resp_out"
    printf '{"type":"thread.started","thread_id":"%s"}\n{"type":"item.completed","item":{"type":"agent_message","text":"%s"}}\n{"type":"turn.completed","usage":{"input_tokens":20,"cached_input_tokens":5,"output_tokens":4}}\n' "$sid" "$esc_out"
  fi
  exit 0
fi

name="one"
case "$input" in
  *two*) name="two" ;;
esac
case "$input" in
  *example.js*) ;;
  *) exit 2 ;;
esac
case "$input" in
  *"+1 | const x=1"*) exit 2 ;;
esac
if [ "$FAIL" = "usage" ]; then printf '%s\n' "$PROVIDER_ERROR" >&2; exit 1; fi
if [ "$FAIL" = "auth" ]; then printf '{"result":"Login expired"}\n'; exit 1; fi
if [ "$FAIL" = "distinct" ]; then printf '%s failed\n' "$name" >&2; exit 3; fi
if [ "$FAIL" = "signal" ]; then trap - TERM; kill -TERM "$$"; exit 143; fi
if [ "$FAIL" = "$name" ]; then exit 3; fi
if [ -n "$PROMPT_PATH" ]; then printf '%s' "$input" > "$PROMPT_PATH"; fi

make_response "$name"
if [ -n "$READY_PATH" ]; then
  printf '%s' "$$" > "$READY_PATH"
fi
if [ -n "$RELEASE_PATH" ]; then
  n=0
  while [ ! -e "$RELEASE_PATH" ]; do
    wait_ms 10
    n=$((n + 1))
    if [ "$n" -ge 3000 ]; then exit 2; fi
  done
else
  wait_ms "$WAIT"
fi
case "$runner" in
  codex)
    json_escape "$resp_out"
    printf '{"type":"thread.started","thread_id":"cold-1"}\n{"type":"item.completed","item":{"type":"agent_message","text":"%s"}}\n{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":2,"output_tokens":3}}\n' "$esc_out"
    ;;
  claude)
    printf '{"structured_output":%s}\n' "$resp_out"
    ;;
  agy)
    printf '{"event":"result","result":{"status":"SUCCESS","structured_output":%s}}\n' "$resp_out"
    ;;
esac
