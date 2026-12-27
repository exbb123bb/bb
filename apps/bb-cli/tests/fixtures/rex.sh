#!/bin/bash
json_args() {
  json_out='['
  sep=''
  for a in "$@"; do
    esc="${a//\\/\\\\}"
    esc="${esc//\"/\\\"}"
    json_out="${json_out}${sep}\"${esc}\""
    sep=','
  done
  json_out="${json_out}]"
}
if [ "$1" = "whoami" ]; then exit 1; fi
if [ "$1" = "do" ] && [ "$2" = "-e" ]; then
  case "$3" in
    *client.list*)
      printf '{"clients":[{"client_id":"cli-1","connection_state":"connected","info":{"kind":"cli"}},{"client_id":"app-1","connection_state":"connected","info":{"kind":"app"},"session_ids":["sess-1"]}]}\n'
      exit 0
      ;;
  esac
  if [ "$FAKE_REX_NO_SESSION" = "1" ]; then
    printf '{"sessions":[]}\n'
  else
    printf '{"sessions":[{"session_id":"sess-1","label":"open-app"}]}\n'
  fi
  exit 0
fi
json_args "$@"
printf '{"tool":"rex","args":%s}\n' "$json_out" >> "$HOME/invocations.jsonl"
case " $* " in
  *" session.select "*)
    if [ "$FAKE_REX_SELECT_FAIL" = "1" ]; then
      echo "remote control is disabled" >&2
      exit 1
    fi
    ;;
esac
printf '{"ok":true,"window_id":"win-42"}\n'
