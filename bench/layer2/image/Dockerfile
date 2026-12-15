# Shared Layer 2 image. Build from the repository root:
#   uv run --project server python bench/run.py image
# The command sends a filtered tar context on stdin: tracked files plus untracked files that Git
# does not ignore.
# The image holds no token. Tokens reach a container only through environment variables.
FROM node:22-bookworm AS tree
# Allowlist. Only the plugin, the server, and the Layer 2 files that the image needs enter the
# build. Probe and task oracles, verifiers, and personas stay out of the image.
# Dockerfile.dockerignore holds the same allowlist for BuildKit. The legacy builder ignores that
# file, and the COPY lines below then take only these paths from the context.
COPY .claude-plugin /tree/.claude-plugin
COPY plugin /tree/plugin
COPY server /tree/server
COPY bench/layer2/image/arm-launch.sh /tree/bench/layer2/image/arm-launch.sh
COPY bench/layer2/config /tree/bench/layer2/config
RUN find /tree \( -name node_modules -o -name .venv -o -name __pycache__ -o -name .pytest_cache \
        -o -name .ruff_cache -o -name .complexipy_cache \) -prune -exec rm -rf {} +

FROM node:22-bookworm

COPY --from=ghcr.io/astral-sh/uv:0.11.26 /uv /uvx /usr/local/bin/

# Pins match the versions that BenchFlow 0.10.5 pins: Claude Code, Codex, and the Claude Code ACP
# adapter. Arms run the adapter through /opt/refract-bench/arm-launch.sh.
RUN npm install -g @anthropic-ai/claude-code@2.1.316 @openai/codex@0.159.3 \
        @agentclientprotocol/claude-agent-acp@0.81.2 \
    && npm cache clean --force

RUN apt-get update -qq \
    && apt-get install -y -qq --no-install-recommends git curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=tree /tree /opt/refract
WORKDIR /opt/refract/server
ENV UV_PYTHON_INSTALL_DIR=/opt/uv-python UV_LINK_MODE=copy
RUN uv sync --all-extras

# refract stays off the default PATH. Arm C adds /opt/refract-bin to PATH.
RUN mkdir -p /opt/refract-bin /opt/refract-bench \
    && install -m 0755 /opt/refract/bench/layer2/image/arm-launch.sh /opt/refract-bench/arm-launch.sh \
    && printf '#!/bin/sh\nexec /opt/refract/server/.venv/bin/refract "$@"\n' > /opt/refract-bin/refract \
    && chmod 0755 /opt/refract-bin/refract

WORKDIR /app
