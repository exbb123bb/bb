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
json_args "$@"
printf '{"tool":"%s","args":%s}\n' "${0##*/}" "$json_out" >> "$HOME/invocations.jsonl"
