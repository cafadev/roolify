# A droplet in a container, for the dev stack: dockerd, Caddy, the panel and
# every app run inside one container whose memory limit plays the server's
# RAM (scripts/dev-stack.sh up --memory 1g). Runs privileged.
FROM roolify-dev-runtime
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends docker-ce containerd.io iptables procps socat; \
    rm -rf /var/lib/apt/lists/*
COPY droplet-entrypoint.sh /usr/local/bin/droplet-entrypoint
ENTRYPOINT ["/usr/local/bin/droplet-entrypoint"]
