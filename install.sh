#!/bin/sh
set -eu

cd "$(dirname "$0")"
exec cargo install --path apps/bb-cli --locked
