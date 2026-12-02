# What the panel needs on its host to build apps from Git: git and ssh to
# clone, the docker CLI with buildx to build and compose to run Compose apps, and railpack for repos
# without a Dockerfile. The install script puts the same tools on a droplet;
# the dev stack runs the panel in this image.
FROM debian:12-slim

ARG RAILPACK=0.43.0
ARG RAILPACK_SHA256_ARM64=732ece14eb4f4676a43ebba19431f954edf7b130acb76159ef0f2ff86ac42ac9
ARG RAILPACK_SHA256_X86_64=248a8f60f36854aabed6124113631078a802de3461660855fc4de9c26065c1fb

RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates curl git openssh-client; \
    install -m 0755 -d /etc/apt/keyrings; \
    curl -fsSL https://download.docker.com/linux/debian/gpg -o /etc/apt/keyrings/docker.asc; \
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian bookworm stable" \
      > /etc/apt/sources.list.d/docker.list; \
    apt-get update; \
    apt-get install -y --no-install-recommends docker-ce-cli docker-buildx-plugin docker-compose-plugin; \
    case "$(uname -m)" in \
      aarch64) arch=arm64; sum="$RAILPACK_SHA256_ARM64" ;; \
      x86_64) arch=x86_64; sum="$RAILPACK_SHA256_X86_64" ;; \
      *) echo "unsupported arch $(uname -m)"; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/railpack.tgz \
      "https://github.com/railwayapp/railpack/releases/download/v${RAILPACK}/railpack-v${RAILPACK}-${arch}-unknown-linux-musl.tar.gz"; \
    echo "$sum  /tmp/railpack.tgz" | sha256sum -c -; \
    tar -xzf /tmp/railpack.tgz -C /usr/local/bin railpack; \
    rm -rf /tmp/railpack.tgz /var/lib/apt/lists/*; \
    railpack --version
