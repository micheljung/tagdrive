#!/usr/bin/env bash
# Docker smoke test (AC28): builds the `runtime` and `mock-idp` images, runs both on a private network, then from
# helper containers on that network: /healthz, /readyz, the embedded SPA, a browser-style OIDC login (curl cookie
# jar), PAT creation via the session (CSRF header), bearer access and a tagdrive-cli upload/download round-trip
# with a byte-for-byte comparison; finally a graceful stop (exit code 0).
#
# All HTTP traffic stays inside the Docker network, so the script works even when the Docker daemon runs in another
# network namespace than this shell (e.g. rootless Podman). Files move in and out with `docker cp`.
#
# Environment overrides:
#   DOCKER            docker CLI (default: docker)
#   SMOKE_IMAGE       runtime image tag (default: tagdrive:smoke)
#   SMOKE_IDP_IMAGE   mock-idp image tag (default: tagdrive-mock-idp:smoke)
#   SMOKE_CURL_IMAGE  image with curl (default: docker.io/curlimages/curl:8.17.0)
#   SMOKE_SKIP_BUILD  1 = use existing images (e.g. built by CI with a layer cache)
#   SMOKE_FILE_BYTES  size of the round-trip file (default: 6 MiB, several blocks)
set -euo pipefail
cd "$(dirname "$0")/.."

DOCKER=${DOCKER:-docker}
IMAGE=${SMOKE_IMAGE:-tagdrive:smoke}
IDP_IMAGE=${SMOKE_IDP_IMAGE:-tagdrive-mock-idp:smoke}
CURL_IMAGE=${SMOKE_CURL_IMAGE:-docker.io/curlimages/curl:8.17.0}
FILE_BYTES=${SMOKE_FILE_BYTES:-6291456}
NAME=tagdrive-smoke-$$
NET=$NAME
WORK=$NAME-work
BASE=http://tagdrive:8080
TMP=$(mktemp -d)

log() { printf '\n==> %s\n' "$*"; }
fail() {
  echo "docker-smoke: FAIL: $*" >&2
  for c in "$NAME-srv" "$NAME-idp"; do
    echo "--- logs $c" >&2
    $DOCKER logs "$c" 2>&1 | tail -n 60 >&2 || true
  done
  exit 1
}
cleanup() {
  $DOCKER rm -f "$NAME-srv" "$NAME-idp" "$NAME-files" >/dev/null 2>&1 || true
  $DOCKER volume rm -f "$NAME-data" "$WORK" >/dev/null 2>&1 || true
  $DOCKER network rm "$NET" >/dev/null 2>&1 || true
  rm -rf "$TMP"
}
trap cleanup EXIT

# curl inside the network; cookie jar and outputs live on the shared work volume.
curlc() {
  $DOCKER run --rm --network "$NET" --user 0:0 -v "$WORK:/work" "$CURL_IMAGE" -sS "$@"
}
cli() {
  $DOCKER run --rm --network "$NET" --user 0:0 -v "$WORK:/work" -e TAGDRIVE_CLI_CONFIG=/work/cli.toml \
    -e HOME=/work -e TAGDRIVE_TOKEN="${PAT:-}" --entrypoint /usr/local/bin/tagdrive-cli "$IDP_IMAGE" "$@"
}

if [ "${SMOKE_SKIP_BUILD:-0}" != 1 ]; then
  log "build images"
  $DOCKER build --target mock-idp -t "$IDP_IMAGE" .
  $DOCKER build --target runtime -t "$IMAGE" .
fi

[ "$($DOCKER image inspect -f '{{.Config.User}}' "$IMAGE")" = "10001:10001" ] || fail "runtime image must run as 10001:10001"

log "start mock IdP and tagdrive"
$DOCKER network create "$NET" >/dev/null
$DOCKER volume create "$WORK" >/dev/null
$DOCKER run -d --name "$NAME-idp" --network "$NET" --network-alias mock-idp \
  -e MOCK_IDP_ISSUER=http://mock-idp:8081 "$IDP_IMAGE" >/dev/null
$DOCKER run -d --name "$NAME-srv" --network "$NET" --network-alias tagdrive \
  -v "$NAME-data:/data" \
  -e TAGDRIVE_SERVER__PUBLIC_URL="$BASE" \
  -e TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP=true \
  -e TAGDRIVE_STORAGE__MIN_FREE_BYTES=0 \
  -e TAGDRIVE_OIDC__ISSUER=http://mock-idp:8081 \
  -e TAGDRIVE_OIDC__CLIENT_ID=tagdrive \
  -e TAGDRIVE_OIDC__CLIENT_SECRET=tagdrive-secret \
  "$IMAGE" >/dev/null

log "wait for /readyz"
ready=
for _ in $(seq 1 60); do
  code=$(curlc -o /dev/null -w '%{http_code}' "$BASE/readyz" 2>/dev/null || true)
  if [ "$code" = 200 ]; then ready=1; break; fi
  sleep 1
done
[ -n "$ready" ] || fail "/readyz not 200 (last: ${code:-none})"
[ "$(curlc -o /dev/null -w '%{http_code}' "$BASE/healthz")" = 200 ] || fail "/healthz"

log "embedded SPA"
index=$(curlc "$BASE/")
grep -q '/assets/' <<<"$index" || fail "GET / is not the built SPA index.html"
grep -q 'web UI was not built' <<<"$index" && fail "image embeds the stub UI"
[ "$(curlc -o /dev/null -w '%{http_code}' "$BASE/some/client/route")" = 200 ] || fail "SPA fallback"

log "browser login via mock IdP (cookie jar)"
JAR=(-c /work/jar -b /work/jar)
authorize=$(curlc "${JAR[@]}" -o /dev/null -w '%{redirect_url}' "$BASE/auth/login?login_hint=admin")
case $authorize in http://mock-idp:8081/*) ;; *) fail "login did not redirect to the IdP: $authorize" ;; esac
callback=$(curlc "${JAR[@]}" -o /dev/null -w '%{redirect_url}' "$authorize")
case $callback in "$BASE/auth/callback?"*) ;; *) fail "IdP did not redirect to the callback: $callback" ;; esac
[ "$(curlc "${JAR[@]}" -o /dev/null -w '%{http_code}' "$callback")" = 303 ] || fail "callback"
me=$(curlc "${JAR[@]}" -f "$BASE/api/v1/me") || fail "GET /api/v1/me with the session"
grep -q '"is_admin":true' <<<"$me" || fail "admin persona is not admin: $me"

log "create PAT through the session"
tok=$(curlc "${JAR[@]}" -f -X POST -H 'X-TagDrive-Request: 1' -H "Origin: $BASE" \
  -H 'Content-Type: application/json' -d '{"name":"docker-smoke"}' "$BASE/api/v1/tokens") || fail "POST /tokens"
PAT=$(sed -n 's/.*"token":"\([^"]*\)".*/\1/p' <<<"$tok")
[ -n "$PAT" ] || fail "no token in response"
[ "$(curlc -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $PAT" "$BASE/api/v1/me")" = 200 ] \
  || fail "bearer GET /me"

log "CLI round-trip ($FILE_BYTES bytes)"
head -c "$FILE_BYTES" /dev/urandom >"$TMP/in.bin"
$DOCKER create --name "$NAME-files" -v "$WORK:/work" "$IDP_IMAGE" >/dev/null
$DOCKER cp "$TMP/in.bin" "$NAME-files:/work/in.bin"
cli login --server "$BASE" >/dev/null || fail "tagdrive-cli login"
cli upload --json /work/in.bin / || fail "tagdrive-cli upload"
cli download --json /in.bin /work/out.bin || fail "tagdrive-cli download"
$DOCKER cp "$NAME-files:/work/out.bin" "$TMP/out.bin"
cmp "$TMP/in.bin" "$TMP/out.bin" || fail "downloaded file differs"

log "graceful stop"
$DOCKER stop -t 20 "$NAME-srv" >/dev/null
[ "$($DOCKER inspect -f '{{.State.ExitCode}}' "$NAME-srv")" = 0 ] || fail "tagdrive exit code after SIGTERM"

echo
echo "docker-smoke: OK"
