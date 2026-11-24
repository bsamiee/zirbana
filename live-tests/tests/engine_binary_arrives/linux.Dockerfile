# One clean Linux holding each package manager the trial installs by, at the versions `mise.toml` pins, and nothing of zirbana
FROM mcr.microsoft.com/dotnet/sdk:11.0.100
COPY --from=node:26.13.1-trixie-slim /usr/local/bin/node /usr/local/bin/node
COPY --from=node:26.13.1-trixie-slim /usr/local/lib/node_modules /usr/local/lib/node_modules
COPY --from=ghcr.io/astral-sh/uv:0.13.9 /uv /usr/local/bin/uv
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
 && npm install --global pnpm@12.23.0 \
 && uv python install 3.15.2
ENV DOTNET_NOLOGO=1 DOTNET_CLI_TELEMETRY_OPTOUT=1 UV_PYTHON_DOWNLOADS=never
