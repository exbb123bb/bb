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
if [ "$1" = "ls" ]; then
  if [ -n "$FAKE_HERDR_EXISTING" ]; then
    printf '{"spaces":[{"id":"sp-9","machine":null,"folder":"%s"}]}\n' "$FAKE_HERDR_EXISTING"
  else
    printf '{"spaces":[]}\n'
  fi
  exit 0
fi
json_args "$@"
printf '{"tool":"herdr-app","args":%s}\n' "$json_out" >> "$HOME/invocations.jsonl"
