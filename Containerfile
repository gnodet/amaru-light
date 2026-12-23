# The ripwire release to build; a tag of github.com/redhat-et/ripwire.
ARG RIPWIRE_VERSION=v0.7.0
# The Wanaku release to bundle; a tag of quay.io/wanaku/wanaku-server, the
# full variant (with its Admin UI), built for x86_64 and aarch64.
ARG WANAKU_VERSION=0.3.1

# The web page, embedded into the daemon by the backend stage.
FROM docker.io/library/node:22-bookworm-slim AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM docker.io/library/rust:1.98-bookworm AS backend
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
COPY guard/ guard/
# Workspace members: cargo reads their manifests, the image ships neither.
COPY bot/ bot/
COPY simhub/ simhub/
COPY prompts/ prompts/
COPY --from=web /web/dist web/dist
# amaru-guard links a prebuilt ONNX Runtime that the build downloads.
RUN cargo build --release --locked -p amaru-light -p amaru-guard

# ripwire (https://github.com/redhat-et/ripwire), a code map tool that lets
# agents find the code for a task in few tokens. It is built on the same
# Fedora release as the runtime image, so it links the final libstdc++. On
# x86-64 it needs an x86-64-v3 CPU (AVX2), as the ripwire release binaries do.
# The agent skills are kept next to the binary; the entrypoint activates them.
FROM registry.fedoraproject.org/fedora:45 AS ripwire
ARG RIPWIRE_VERSION
RUN dnf install --assumeyes --setopt=install_weak_deps=False gcc-c++ cmake make git-core \
    && dnf clean all
RUN git clone --quiet --depth 1 --branch "${RIPWIRE_VERSION}" \
        https://github.com/redhat-et/ripwire.git /src/ripwire \
    && cmake -S /src/ripwire -B /src/ripwire/build -DCMAKE_BUILD_TYPE=Release \
    && cmake --build /src/ripwire/build --target ripwire --parallel \
    && install -D -t /out/bin /src/ripwire/build/ripwire \
    && mkdir -p /out/share/ripwire \
    && cp -R /src/ripwire/skills /out/share/ripwire/skills

# Wanaku (https://github.com/wanaku-ai/wanaku), the MCP gateway every agent
# reaches its MCP servers through. The binary embeds its Admin UI. Its image
# is built on fedora-minimal:44 and this one on 45: the libraries it links
# (glibc, OpenSSL, libstdc++) keep their sonames, and scripts/test-image.sh
# checks that it runs.
FROM quay.io/wanaku/wanaku-server:${WANAKU_VERSION} AS wanaku

FROM registry.fedoraproject.org/fedora-minimal:45
# ripwire needs `libstdc++`; its skills installer needs `bash` and `diffutils`.
# The agents run shell commands that use `patch`, `rg`, `find`, `jq`, `which`,
# `ps`, `less`, `tar`, `gzip` and `unzip`.
# Jira projects are read with `curl`; the minimal image may already have it.
# Node.js and npm install the agent CLIs from the web page's Agents page:
# Amaru does not ship the CLIs themselves.
RUN microdnf install -y --setopt=install_weak_deps=0 ca-certificates gh git-core openssh-clients shadow-utils \
        bash diffutils libstdc++ nodejs npm \
        patch ripgrep findutils jq which procps-ng less tar gzip unzip \
    && { command -v curl >/dev/null || microdnf install -y --setopt=install_weak_deps=0 curl; } \
    && microdnf clean all \
    && useradd --create-home --uid 1000 amaru

COPY --from=ripwire /out/bin/ripwire /usr/local/bin/ripwire
COPY --from=ripwire /out/share/ripwire/ /usr/local/share/ripwire/
COPY --from=wanaku /usr/local/bin/wanaku-server /usr/local/bin/wanaku-server

WORKDIR /app
COPY --from=backend /build/target/release/amaru bin/amaru
# The prompt guard, on PATH where the daemon looks for it by default. Its
# model is downloaded at the first start into ~/.cache/amaru-guard.
COPY --from=backend /build/target/release/amaru-guard /usr/local/bin/amaru-guard
COPY examples/ examples/
COPY packaging/container-entrypoint.sh entrypoint
# Wanaku's settings: auditing only. A file mounted at /config/wanaku.yaml is
# used instead.
COPY packaging/wanaku.yaml wanaku.yaml
# Keep the state (database, mirrors, worktrees) on a volume at /data. With
# no settings file the daemon uses /data and is set up on the web page; a
# file mounted at /config/amaru.yaml is read instead (set `state_dir: /data`
# and `web.listen: 0.0.0.0:8765` in it).
RUN chmod +x entrypoint \
    && mkdir -p /config /data \
    && chown amaru:amaru /config /data

ENV HOME=/home/amaru
# Agent CLIs installed from the web page land in ~/.local, on the home
# volume, and come first.
ENV PATH=/home/amaru/.local/bin:$PATH
USER amaru
VOLUME ["/data"]
# The web interface. Without AMARU_WEB_TOKEN, the daemon prints a token at
# the first start and keeps it in /data/web-token.
EXPOSE 8765
# Wanaku's Admin UI and management API, which have no authentication:
# publish it only where the web page is (-p 127.0.0.1:8080:8080), and set
# AMARU_WANAKU_UI_PORT when the host port is not 8080. Its MCP
# (8081), inference (8083) and A2A (8084) listeners stay inside the
# container, where a project's tests cannot bind those ports.
# AMARU_WANAKU=0 runs the daemon without Wanaku.
EXPOSE 8080
ENTRYPOINT ["/app/entrypoint"]
CMD ["serve"]
