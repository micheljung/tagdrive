#!/usr/bin/env bash
# Upload routes must stream request bodies (plan §3.13): no whole-body extractors or buffering helpers in the
# block and upload-session handlers. JSON bodies elsewhere go through limits::read_json (size cap + permit).
set -euo pipefail
cd "$(dirname "$0")/.."

files=(crates/tagdrive-server/src/api/blocks.rs crates/tagdrive-server/src/api/uploads.rs)
pattern='\bBytes\b|BytesMut|to_bytes|\.collect\(\)\.await|Json<[A-Za-z]+>\s*[,)]\s*$|body:\s*String|\bForm<'
status=0
for f in "${files[@]}"; do
  [ -f "$f" ] || { echo "check-no-buffering: $f missing" >&2; exit 1; }
  # Ignore comment lines; flag extractor-style uses.
  if grep -nE "$pattern" "$f" | grep -vE '^[0-9]+:\s*//' | grep -vE '\) -> ApiResult<Json<'; then
    echo "check-no-buffering: $f buffers a request body (use Body + api::body_reader)" >&2
    status=1
  fi
done
# Handlers must take the raw body for streaming.
grep -q 'body_reader(body)' crates/tagdrive-server/src/api/blocks.rs || { echo "check-no-buffering: blocks PUT not streamed" >&2; status=1; }
grep -q 'body_reader(body)' crates/tagdrive-server/src/api/uploads.rs || { echo "check-no-buffering: uploads PATCH not streamed" >&2; status=1; }
[ "$status" -eq 0 ] && echo "check-no-buffering: ok"
exit "$status"
