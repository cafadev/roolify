#!/usr/bin/env bash
# Install Roolify on a fresh Ubuntu 22.04/24.04 or Debian 12 server, as root:
#
#   curl -fsSL https://github.com/cafadev/roolify/releases/latest/download/install.sh | sudo bash
#
# It installs Docker (with compose and buildx), git and railpack, adds swap
# below 2 GiB of RAM (1 GiB on a disk under 20 GiB, else 2), verifies the release signature, writes the
# systemd units and asks in the terminal for the admin and an optional panel
# domain. Running it again keeps the data, the secrets and the admin, and
# installs the release again.
#
# Overrides: ROOLIFY_REPO (owner/name), ROOLIFY_VERSION (a tag, default the
# latest), ROOLIFY_TARBALL (a local release tarball, its .minisig beside it),
# ROOLIFY_ADMIN_EMAIL, ROOLIFY_ADMIN_PASSWORD, ROOLIFY_PANEL_DOMAIN,
# ROOLIFY_ACME_EMAIL (skip the questions).
set -euo pipefail

REPO=${ROOLIFY_REPO:-cafadev/roolify}
RELEASE=${ROOLIFY_VERSION:-latest}
# The release signing key; the binary embeds the same one.
PUBKEY=RWTZip8h/zwl1W6+67qaAAIfkOb+MmFL1FgOf99cuAEqOsxZMqpRPqw8
RAILPACK=0.43.0
RAILPACK_SHA256_ARM64=732ece14eb4f4676a43ebba19431f954edf7b130acb76159ef0f2ff86ac42ac9
RAILPACK_SHA256_X86_64=248a8f60f36854aabed6124113631078a802de3461660855fc4de9c26065c1fb

BIN=/usr/local/bin/roolify
LIB=/usr/local/lib/roolify
ETC=/etc/roolify
DATA=/var/lib/roolify
ENV_FILE=$ETC/roolify.env

say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
die() { printf 'roolify install: %s\n' "$*" >&2; exit 1; }

# Read an answer from the terminal, even when the script comes from a pipe.
ask() {
  local var=$1 prompt=$2 value=""
  # Set, even to empty, counts as answered: ROOLIFY_PANEL_DOMAIN= means none.
  if [ -n "${!var+x}" ]; then return; fi
  [ -r /dev/tty ] || die "no terminal to ask for $var; set it in the environment"
  read -rp "$prompt" value </dev/tty
  printf -v "$var" '%s' "$value"
}

# Everything runs from main, called on the last line: a download cut short
# by the network defines a function and runs nothing.
main() {
[ "$(id -u)" = 0 ] || die "run it as root (sudo bash)"
# In a subshell: os-release defines VERSION, NAME and others.
# shellcheck disable=SC1091
os=$(. /etc/os-release && echo "$ID:$VERSION_ID")
# shellcheck disable=SC1091
pretty=$(. /etc/os-release && echo "$PRETTY_NAME")
case "$os" in
  ubuntu:22.04 | ubuntu:24.04 | debian:12) ;;
  *) die "unsupported system: $pretty (Ubuntu 22.04/24.04 or Debian 12)" ;;
esac
case "$(uname -m)" in
  x86_64) ARCH=x86_64 RP_ARCH=x86_64 RP_SUM=$RAILPACK_SHA256_X86_64 ;;
  aarch64) ARCH=aarch64 RP_ARCH=arm64 RP_SUM=$RAILPACK_SHA256_ARM64 ;;
  *) die "unsupported CPU: $(uname -m)" ;;
esac

say "Installing packages"
export DEBIAN_FRONTEND=noninteractive
# </dev/null: under `curl | bash`, stdin is the rest of this script.
apt-get update -qq </dev/null
apt-get install -y -qq ca-certificates curl git openssh-client minisign >/dev/null </dev/null

if ! command -v docker >/dev/null || ! docker compose version >/dev/null 2>&1 || ! docker buildx version >/dev/null 2>&1; then
  say "Installing Docker"
  curl -fsSL https://get.docker.com | sh >/dev/null
fi
systemctl enable --now docker >/dev/null
# Cap every container's log by default, as the panel does on the containers
# it creates (engine::LOG_OPTS). A daemon.json that exists is never touched.
daemon_json=/etc/docker/daemon.json
if [ ! -s "$daemon_json" ]; then
  mkdir -p /etc/docker
  printf '{\n  "log-driver": "json-file",\n  "log-opts": { "max-size": "10m", "max-file": "3" }\n}\n' >"$daemon_json"
  # The default reaches new containers after a Docker restart: restart now
  # only while nothing runs, else at the next reboot.
  if [ -z "$(docker ps -q 2>/dev/null)" ]; then
    systemctl restart docker
  fi
elif ! grep -q '"log-opts"' "$daemon_json"; then
  say "Note: $daemon_json sets no log-opts; only the containers Roolify creates have a capped log"
fi
apt-get clean

mem_kib=$(awk '/MemTotal/ {print $2}' /proc/meminfo)
# Swap lives on the same disk as builds: 1 GiB on a disk under 20 GiB (the
# $4 droplet has 10), 2 GiB otherwise.
disk_gib=$(df --output=size -BG / | tail -1 | tr -dc 0-9)
swap_gib=2
[ "$disk_gib" -lt 20 ] && swap_gib=1
if [ "$mem_kib" -lt $((2 * 1024 * 1024)) ] && [ -z "$(swapon --show --noheadings)" ]; then
  say "Adding $swap_gib GiB of swap"
  if ! swapon /swapfile 2>/dev/null; then
    # A file left half made by an earlier run, or none yet. fallocate is not
    # supported on every file system; dd always is.
    rm -f /swapfile
    fallocate -l "${swap_gib}G" /swapfile 2>/dev/null || dd if=/dev/zero of=/swapfile bs=1M count=$((swap_gib * 1024)) status=none
    chmod 600 /swapfile
    mkswap /swapfile >/dev/null
    swapon /swapfile
  fi
  grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >>/etc/fstab
fi

if ! railpack --version 2>/dev/null | grep -q "$RAILPACK"; then
  say "Installing railpack $RAILPACK"
  tmp=$(mktemp -d)
  curl -fsSL -o "$tmp/railpack.tgz" \
    "https://github.com/railwayapp/railpack/releases/download/v${RAILPACK}/railpack-v${RAILPACK}-${RP_ARCH}-unknown-linux-musl.tar.gz"
  echo "$RP_SUM  $tmp/railpack.tgz" | sha256sum -c - >/dev/null || die "railpack checksum mismatch"
  tar -xzf "$tmp/railpack.tgz" -C /usr/local/bin railpack
  rm -rf "$tmp"
fi

say "Installing Roolify ($RELEASE)"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
name=roolify-$ARCH-linux.tar.gz
if [ -n "${ROOLIFY_TARBALL:-}" ]; then
  cp "$ROOLIFY_TARBALL" "$tmp/$name"
  cp "$ROOLIFY_TARBALL.minisig" "$tmp/$name.minisig"
else
  if [ "$RELEASE" = latest ]; then
    base=https://github.com/$REPO/releases/latest/download
  else
    base=https://github.com/$REPO/releases/download/$RELEASE
  fi
  curl -fsSL -o "$tmp/$name" "$base/$name"
  curl -fsSL -o "$tmp/$name.minisig" "$base/$name.minisig"
fi
# Nothing from the tarball is used before its signature checks out.
minisign -Vq -P "$PUBKEY" -m "$tmp/$name" -x "$tmp/$name.minisig" || die "the release signature does not verify"
mkdir -p "$tmp/x"
tar --no-same-owner -xzf "$tmp/$name" -C "$tmp/x" roolify config/production.yaml
install -d -m 0755 "$ETC/config" "$LIB"
install -d -m 0700 "$DATA"
install -m 0755 "$tmp/x/roolify" "$BIN.new" && mv -f "$BIN.new" "$BIN"
install -m 0644 "$tmp/x/config/production.yaml" "$ETC/config/production.yaml"

# The admin exists once this marker does, even if an earlier run stopped
# midway (a mistyped password leaves a database but no admin).
first_install=false
[ -f "$DATA/.admin-created" ] || first_install=true
if [ ! -f "$ENV_FILE" ]; then
  ask ROOLIFY_PANEL_DOMAIN "Panel domain, pointed at this server (leave empty to use its IP): "
  if [ -n "${ROOLIFY_PANEL_DOMAIN:-}" ]; then
    ask ROOLIFY_ACME_EMAIL "Email for Let's Encrypt notices: "
  fi
  # These go into a file systemd and this script both read: plain values only.
  [[ "${ROOLIFY_PANEL_DOMAIN:-}" =~ ^[A-Za-z0-9.-]*$ ]] || die "the domain may hold letters, digits, dots and dashes only"
  [[ "${ROOLIFY_ACME_EMAIL:-}" =~ ^[A-Za-z0-9._%+@-]*$ ]] || die "that email address has characters this script does not accept"
  ip=${ROOLIFY_PUBLIC_IP:-$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{for (i = 1; i < NF; i++) if ($i == "src") print $(i + 1)}')}
  [[ "$ip" =~ ^[0-9.]+$ ]] || die "could not find this server's IPv4 address; set ROOLIFY_PUBLIC_IP"
  secret=$(head -c 48 /dev/urandom | od -An -tx1 | tr -d ' \n')
  (
    umask 077
    cat >"$ENV_FILE" <<ENV
LOCO_ENV=production
LOCO_CONFIG_FOLDER=$ETC/config
ROOLIFY_DATA_DIR=$DATA
ROOLIFY_SESSION_SECRET=$secret
ROOLIFY_PUBLIC_IP=$ip
ROOLIFY_PANEL_DOMAIN=${ROOLIFY_PANEL_DOMAIN:-}
ROOLIFY_ACME_EMAIL=${ROOLIFY_ACME_EMAIL:-}
ENV
  )
fi

# Caddy's container mounts /run/roolify, so systemd must not delete it on stop.
echo 'd /run/roolify 0755 root root -' >/etc/tmpfiles.d/roolify.conf
systemd-tmpfiles --create /etc/tmpfiles.d/roolify.conf

cat >"$LIB/rollback.sh" <<'SH'
#!/bin/sh
# Runs when roolify.service fails to start again and again. After an update
# it puts back the previous binary, config and database; otherwise it does
# nothing, so a plain crash is left for the admin to read in the journal.
set -eu
marker=/var/lib/roolify/updates/pending
[ -f "$marker" ] || exit 0
snapshot=$(cat "$marker")
cp -f /usr/local/bin/roolify.prev /usr/local/bin/roolify
[ -f /etc/roolify/config/production.yaml.prev ] && cp -f /etc/roolify/config/production.yaml.prev /etc/roolify/config/production.yaml
if [ -f "$snapshot" ]; then
  rm -f /var/lib/roolify/roolify.db-wal /var/lib/roolify/roolify.db-shm
  cp -f "$snapshot" /var/lib/roolify/roolify.db
fi
rm -f "$marker"
systemctl reset-failed roolify.service
systemctl start --no-block roolify.service
SH
chmod 0755 "$LIB/rollback.sh"

cat >/etc/systemd/system/roolify-rollback.service <<UNIT
[Unit]
Description=Put back the previous Roolify after a failed update

[Service]
Type=oneshot
ExecStart=$LIB/rollback.sh
UNIT

cat >/etc/systemd/system/roolify.service <<UNIT
[Unit]
Description=Roolify panel
After=docker.service network-online.target
Requires=docker.service
Wants=network-online.target
OnFailure=roolify-rollback.service
StartLimitIntervalSec=60
StartLimitBurst=5

[Service]
EnvironmentFile=$ENV_FILE
# This unit restarts and rolls back the panel: self-update may run.
Environment=ROOLIFY_SELF_UPDATE=1
WorkingDirectory=$DATA
ExecStart=$BIN start --server-and-worker -e production
Restart=always
RestartSec=3

[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload

if $first_install; then
  ask ROOLIFY_ADMIN_EMAIL "Admin email: "
  say "Creating the admin (the password is asked here, never over the web)"
  (
    set -a
    # shellcheck disable=SC1090
    . "$ENV_FILE"
    set +a
    cd "$DATA"
    if [ -n "${ROOLIFY_ADMIN_PASSWORD:-}" ]; then
      out=$(ROOLIFY_ADMIN_PASSWORD=$ROOLIFY_ADMIN_PASSWORD "$BIN" -e production task create_admin "email:$ROOLIFY_ADMIN_EMAIL" </dev/null 2>&1) || status=$?
    else
      out=$("$BIN" -e production task create_admin "email:$ROOLIFY_ADMIN_EMAIL" </dev/tty 2>&1) || status=$?
    fi
    # An install from before the marker existed already has its admin.
    if [ "${status:-0}" != 0 ] && ! grep -q "an admin already exists" <<<"$out"; then
      printf '%s\n' "$out" | tail -5 >&2
      die "could not create the admin; run the script again"
    fi
  )
  touch "$DATA/.admin-created"
fi

say "Starting Roolify"
systemctl enable roolify.service >/dev/null
systemctl restart roolify.service
for _ in $(seq 1 60); do
  [ -S /run/roolify/web.sock ] && break
  sleep 1
done
[ -S /run/roolify/web.sock ] || die "the panel did not start; see: journalctl -u roolify -n 50"

# shellcheck disable=SC1090
. "$ENV_FILE"
if [ -n "${ROOLIFY_PANEL_DOMAIN:-}" ]; then
  url=https://$ROOLIFY_PANEL_DOMAIN
else
  url=http://$(echo "$ROOLIFY_PUBLIC_IP" | tr . -).sslip.io
fi
# Next to another platform's proxy (Coolify's), Caddy waits off 80/443 and
# the panel answers only through an SSH tunnel: the URL above is not ours.
other=$(docker ps --filter publish=80 --format '{{.Names}}' 2>/dev/null | grep -vx roolify-caddy | head -1 || true)
if [ -n "$other" ]; then
  say "Roolify is up behind an SSH tunnel: $other holds ports 80 and 443"
  echo "From your computer run: ssh -L 8880:127.0.0.1:8880 root@${ROOLIFY_PUBLIC_IP:-<this-server>}"
  echo "then open http://localhost:8880. Settings > Proxy hands the ports over when you are ready."
else
  say "Roolify is up: $url"
fi
if [ "$mem_kib" -lt $((900 * 1024)) ] || [ "$disk_gib" -lt 20 ]; then
  echo
  echo "Note: this server has $((mem_kib / 1024)) MB of memory and ${disk_gib} GB of disk. Apps,"
  echo "databases and Compose services fit. Building from Git needs at least 1 GB of"
  echo "memory and 25 GB of disk; on this server, build images in CI and deploy them"
  echo "as Docker images instead (see the README)."
fi
if $first_install && [ -f "$DATA/secret.key" ]; then
  echo
  echo "Recovery key (shown once). Store it offline: with the S3 backup it restores the panel."
  echo
  echo "  $(base64 -w0 "$DATA/secret.key")"
  echo
fi
}

main "$@"
