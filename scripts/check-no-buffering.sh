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
# Handlers must take the raw body and stream it through api::body_reader (StreamReader wrapped in the
# limits::IdleTimeout adapter) into the service.
streams() { # file, service method
  grep -qE 'body_reader\(state\.limits\(\), body\)' "$1" && grep -qE "\.$2\(" "$1"
}
streams crates/tagdrive-server/src/api/blocks.rs put_block || { echo "check-no-buffering: blocks PUT not streamed" >&2; status=1; }
streams crates/tagdrive-server/src/api/uploads.rs append_upload || { echo "check-no-buffering: uploads PATCH not streamed" >&2; status=1; }
# body_reader itself must stream: StreamReader over the body's data stream, behind the idle timeout, never collected.
mod=crates/tagdrive-server/src/api/mod.rs
reader=$(awk '/^pub\(crate\) fn body_reader/,/^}/' "$mod")
if [ -z "$reader" ] \
  || ! grep -q 'StreamReader::new(body.into_data_stream()' <<<"$reader" \
  || ! grep -q 'IdleTimeout::new' <<<"$reader" \
  || grep -qE "$pattern" <<<"$reader"; then
  echo "check-no-buffering: api::body_reader does not stream the body" >&2
  status=1
fi
[ "$status" -eq 0 ] && echo "check-no-buffering: ok"
exit "$status"
