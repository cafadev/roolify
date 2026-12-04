#!/usr/bin/env bash
# Run the whole stack (panel + Caddy + apps) on a Docker host, the way
# production runs it. For macOS: Docker Desktop cannot share Unix sockets
# with the Mac, so the panel runs in a container on the VM's host network.
#
# Usage: scripts/dev-stack.sh [up [--memory 1g|512m]|down|logs]
# With --memory, everything runs inside one container with that memory
# limit, like a droplet: the panel reads the limit as the server's RAM.
# Then open http://127-0-0-1.sslip.io. Create the admin once with
#   ROOLIFY_ADMIN_PASSWORD=... scripts/dev-stack.sh admin you@example.com
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
data=/tmp/roolify-dev
bin=/tmp/roolify-dev-bin
panel=roolify-dev-panel

common=(
  -v /var/run/docker.sock:/var/run/docker.sock
  -v /run/roolify:/run/roolify
  -v "$data:$data"
  -v "$bin:$bin:ro"
  -v "$root/config:/app/config:ro"
  -v "$root/assets:/app/assets:ro"
  -v /sys/fs/cgroup:/host/cgroup:ro
  -e ROOLIFY_CGROUP_ROOT=/host/cgroup
  -w /app
  -e "ROOLIFY_DATA_DIR=$data/data"
  -e "DATABASE_URL=sqlite://$data/data/roolify.db?mode=rwc"
  -e "QUEUE_URL=sqlite://$data/data/queue.db?mode=rwc"
  -e "ROOLIFY_SESSION_SECRET=dev-only-session-secret-not-for-production-0123456789"
  -e ROOLIFY_PUBLIC_IP=127.0.0.1
)

build() {
  # Built inside Linux; the target dir must stay named `target` under the
  # app (Loco's embedded assets find assets/ from it).
  docker run --rm -v "$root:/src" -v roolify-target:/src/target \
    -v roolify-cargo:/usr/local/cargo/registry -v "$bin:$bin" -w /src rust:1-bookworm \
    bash -c "cargo build --release --locked && cp target/release/roolify $bin/roolify.new && mv $bin/roolify.new $bin/roolify"
}

# The panel's host tools for git builds (git, docker CLI, railpack).
runtime() {
  docker build -q -t roolify-dev-runtime -f "$root/deploy/runtime.Dockerfile" "$root/deploy" >/dev/null
}

droplet=roolify-dev-droplet

# The dev droplet: dockerd, Caddy, the panel and the apps inside one
# container limited to $1 of memory.
droplet_up() {
  build
  runtime
  docker build -q -t roolify-dev-droplet -f "$root/deploy/droplet.Dockerfile" "$root/deploy" >/dev/null
  docker rm -f "$panel" roolify-caddy "$droplet" >/dev/null 2>&1 || true
  docker run -d --name "$droplet" --privileged --cgroupns private \
    --memory "$1" --memory-swap "$1" -p 127.0.0.1:80:80 -p 127.0.0.1:443:443 -p 127.0.0.1:8085:8085 \
    -v roolify-dev-droplet-docker:/var/lib/docker -v roolify-dev-droplet-data:/var/lib/roolify \
    -v "$bin:$bin:ro" -v "$root/config:/app/config:ro" -v "$root/assets:/app/assets:ro" -w /app \
    -e ROOLIFY_DATA_DIR=/var/lib/roolify \
    -e "DATABASE_URL=sqlite:///var/lib/roolify/roolify.db?mode=rwc" \
    -e "QUEUE_URL=sqlite:///var/lib/roolify/queue.db?mode=rwc" \
    -e "ROOLIFY_SESSION_SECRET=dev-only-session-secret-not-for-production-0123456789" \
    -e ROOLIFY_PUBLIC_IP=127.0.0.1 \
    roolify-dev-droplet "$bin/roolify" start --server-and-worker -e production >/dev/null
  for _ in $(seq 1 60); do
    curl -fs -o /dev/null http://127-0-0-1.sslip.io/login && { echo "up (droplet, $1): http://127-0-0-1.sslip.io"; exit 0; }
    sleep 1
  done
  docker logs "$droplet" | tail -20
  echo "the droplet did not answer through Caddy within 60 s" >&2
  exit 1
}

case "${1:-up}" in
  up)
    if [ "${2:-}" = --memory ]; then droplet_up "${3:?usage: dev-stack.sh up --memory 1g}"; fi
    build
    runtime
    docker rm -f "$panel" "$droplet" >/dev/null 2>&1 || true
    docker run --rm -v /run/roolify:/run/roolify -v "$data:$data" alpine \
      sh -c "rm -f /run/roolify/web.sock; mkdir -p $data/data"
    docker run -d --name "$panel" --network host "${common[@]}" roolify-dev-runtime \
      "$bin/roolify" start --server-and-worker -e production >/dev/null
    for _ in $(seq 1 30); do
      curl -fs -o /dev/null http://127-0-0-1.sslip.io/login && { echo "up: http://127-0-0-1.sslip.io"; exit 0; }
      sleep 1
    done
    docker logs "$panel" | tail -20
    echo "the panel did not answer through Caddy within 30 s" >&2
    exit 1
    ;;
  admin)
    : "${ROOLIFY_ADMIN_PASSWORD:?set ROOLIFY_ADMIN_PASSWORD}"
    if docker inspect "$droplet" >/dev/null 2>&1; then
      docker exec -e ROOLIFY_ADMIN_PASSWORD "$droplet" "$bin/roolify" -e production task create_admin "email:${2:?usage: dev-stack.sh admin EMAIL}"
    else
      docker run --rm "${common[@]}" -e ROOLIFY_ADMIN_PASSWORD \
        debian:12-slim "$bin/roolify" -e production task create_admin "email:${2:?usage: dev-stack.sh admin EMAIL}"
    fi
    ;;
  logs) if docker inspect "$droplet" >/dev/null 2>&1; then docker logs -f "$droplet"; else docker logs -f "$panel"; fi ;;
  down) docker rm -f "$panel" roolify-caddy "$droplet" >/dev/null 2>&1 || true ;;
  *) echo "usage: dev-stack.sh [up|down|logs|admin EMAIL]" >&2; exit 2 ;;
esac
