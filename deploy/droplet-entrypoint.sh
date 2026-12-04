#!/bin/sh
# Start dockerd, then the panel, inside the dev droplet.
set -eu
# cgroup v2 allows no process in a cgroup that hands controllers to its
# children: move ours into a leaf before dockerd makes the app cgroups.
if [ -f /sys/fs/cgroup/cgroup.controllers ]; then
  mkdir -p /sys/fs/cgroup/init
  xargs -rn1 < /sys/fs/cgroup/cgroup.procs > /sys/fs/cgroup/init/cgroup.procs 2>/dev/null || true
  sed -e 's/ / +/g' -e 's/^/+/' < /sys/fs/cgroup/cgroup.controllers > /sys/fs/cgroup/cgroup.subtree_control
fi
dockerd >/var/log/dockerd.log 2>&1 &
tries=0
until docker info >/dev/null 2>&1; do
  tries=$((tries + 1))
  if [ "$tries" -gt 120 ]; then cat /var/log/dockerd.log; echo "dockerd did not start" >&2; exit 1; fi
  sleep 0.5
done
mkdir -p /run/roolify "$ROOLIFY_DATA_DIR"
# The panel on localhost:8085 too, for a browser that should see a local
# development host rather than an sslip.io name.
( until [ -S /run/roolify/web.sock ]; do sleep 1; done
  exec socat TCP-LISTEN:8085,reuseaddr,fork UNIX-CONNECT:/run/roolify/web.sock ) &
exec "$@"
