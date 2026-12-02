#!/usr/bin/env bash
# RAM gate: the panel must idle inside 40 MiB and Caddy inside 24 MiB, with
# five apps registered, for SECONDS, without either being OOM-killed.
#
# Usage: scripts/ram-gate.sh SECONDS
# Needs root (it creates /run/roolify) and a Docker host that shares paths
# with this shell. RAM_GATE_BIN skips the release build; RAM_GATE_IMAGE
# picks a runtime image whose glibc matches the build (default ubuntu:24.04).
set -euo pipefail

secs=${1:?usage: ram-gate.sh SECONDS}
root=$(cd "$(dirname "$0")/.." && pwd)
image=${RAM_GATE_IMAGE:-ubuntu:24.04}
work=${RAM_GATE_DIR:-/tmp/roolify-ram-gate}
panel=roolify-ram-gate
caddy=roolify-caddy
mib=$((1024 * 1024))

if [ -z "${RAM_GATE_BIN:-}" ]; then
  cargo build --release --locked --manifest-path "$root/Cargo.toml"
fi
bin=${RAM_GATE_BIN:-${CARGO_TARGET_DIR:-$root/target}/release/roolify}
bin=$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin") # docker -v needs an absolute path

cleanup() { docker rm -f "$panel" "$caddy" >/dev/null 2>&1 || true; }
trap cleanup EXIT
cleanup
rm -rf "$work/data"
mkdir -p "$work/data" /run/roolify
# The panel creates its socket only after migrations and boot: a file left
# by an earlier run would look ready too early.
rm -f /run/roolify/web.sock

# The data dir keeps the same path inside and outside: the panel hands it
# to Docker as Caddy's config mount.
docker run -d --name "$panel" --memory=40m --memory-swap=40m \
  -v /var/run/docker.sock:/var/run/docker.sock \
  -v /run/roolify:/run/roolify \
  -v "$work/data:$work/data" \
  -v "$bin:/usr/local/bin/roolify:ro" \
  -v "$root/config:/app/config:ro" \
  -v "$root/assets:/app/assets:ro" \
  -w /app \
  -e ROOLIFY_DATA_DIR="$work/data" \
  -e DATABASE_URL="sqlite://$work/data/roolify.db?mode=rwc" \
  -e QUEUE_URL="sqlite://$work/data/queue.db?mode=rwc" \
  -e ROOLIFY_SESSION_SECRET="$(head -c 48 /dev/urandom | od -An -tx1 | tr -d ' \n')" \
  -e ROOLIFY_PUBLIC_IP=127.0.0.1 \
  "$image" roolify start --server-and-worker -e production >/dev/null

for _ in $(seq 1 60); do
  [ -S /run/roolify/web.sock ] && break
  if [ "$(docker inspect -f '{{.State.Running}}' "$panel")" != true ]; then
    docker logs "$panel" | tail -20
    echo "ram gate failed: the panel exited during boot" >&2
    exit 1
  fi
  sleep 1
done
[ -S /run/roolify/web.sock ] || { docker logs "$panel" | tail -20; echo "ram gate failed: no panel socket after 60 s" >&2; exit 1; }

sql="INSERT INTO apps (slug, image, port, created_at, updated_at) VALUES"
for i in 1 2 3 4 5; do
  sql="$sql ('app$i', 'traefik/whoami:v1.11.0', 80, datetime('now'), datetime('now'))"
  [ "$i" -lt 5 ] && sql="$sql,"
done
if command -v sqlite3 >/dev/null; then
  sqlite3 "$work/data/roolify.db" "$sql;"
else
  python3 -c 'import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute(sys.argv[2]); c.commit()' "$work/data/roolify.db" "$sql"
fi

docker update --memory=24m --memory-swap=24m "$caddy" >/dev/null
echo "idling for ${secs}s"
sleep "$secs"

status=0
for c in "$panel" "$caddy"; do
  running=$(docker inspect -f '{{.State.Running}}' "$c")
  oom=$(docker inspect -f '{{.State.OOMKilled}}' "$c")
  # Caddy's peak includes its start, before `docker update` set the limit.
  peak=$(docker exec "$c" cat /sys/fs/cgroup/memory.peak 2>/dev/null || echo 0)
  now=$(docker exec "$c" cat /sys/fs/cgroup/memory.current 2>/dev/null || echo 0)
  printf '%-18s running=%s oom_killed=%s current=%s MiB peak=%s MiB\n' "$c" "$running" "$oom" \
    "$(awk -v p="$now" -v m="$mib" 'BEGIN { printf "%.1f", p / m }')" \
    "$(awk -v p="$peak" -v m="$mib" 'BEGIN { printf "%.1f", p / m }')"
  if [ "$running" != true ] || [ "$oom" != false ]; then
    status=1
  fi
done
if [ "$status" -ne 0 ]; then
  docker logs "$panel" | tail -20
  echo "ram gate failed" >&2
  exit 1
fi
echo "ram gate passed"
