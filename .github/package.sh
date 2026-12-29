#!/bin/bash
# Builds a release archive and checksum for each target given.
set -euo pipefail

for target in "$@"; do
  rustup target add "$target"
  cargo build --release --locked --target "$target"
  name="llm-code-$target"
  mkdir "$name"
  cp "target/$target/release/llm-code" README.md LICENSE "$name/"
  tar -czf "$name.tar.gz" "$name"
  shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256"
done

# The first target is always the runner's own, so check that it starts.
"./llm-code-$1/llm-code" --version
