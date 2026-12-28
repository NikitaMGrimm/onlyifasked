FROM node:24.24.0-bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates git ripgrep python3 build-essential \
    && rm -rf /var/lib/apt/lists/* \
    && npm install --global @anthropic-ai/claude-code@2.1.354 @openai/codex@0.180.0 \
    && claude --version && codex --version && npm cache clean --force
ENV CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
COPY coding-agent verdict.json /usr/local/bin/
USER node
CMD ["coding-agent"]
