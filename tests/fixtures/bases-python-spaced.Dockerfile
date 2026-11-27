FROM scratch AS src
ARG SOURCE
ADD ${SOURCE} /
FROM ghcr.io/astral-sh/uv:0.13.10-trixie-slim@sha256:8b48445a9a356d395bc87d0cc15d6a65e91e67424562f6de9fdcd6205ac3f040 AS build
ENV UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_PYTHON_INSTALL_DIR=/python UV_PYTHON_PREFERENCE=only-managed
WORKDIR /repo/my services
COPY --from=src ["my services/.python-version", "/repo/my services/.python-version"]
COPY --from=src ["my services/pyproject.toml", "/repo/my services/pyproject.toml"]
COPY --from=src ["my services/uv.lock", "/repo/my services/uv.lock"]
COPY --from=src ["my services/apps/my ingest/pyproject.toml", "/repo/my services/apps/my ingest/pyproject.toml"]
RUN --mount=type=cache,target=/root/.cache/uv uv sync --project 'apps/my ingest' --frozen --no-install-local
COPY --from=src ["my services/apps/my ingest", "/repo/my services/apps/my ingest"]
RUN install -D -m 0644 /dev/stdin '/repo/my services/apps/my ingest/src/ingest/zirbana/__init__.py' <<'ZIRBANA'
proof = 1
ZIRBANA
RUN --mount=type=cache,target=/root/.cache/uv uv sync --project 'apps/my ingest' --locked --no-editable --no-dev
FROM public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
COPY --from=build ["/python", "/python"]
COPY --from=build ["/repo/my services/.venv", "/repo/my services/.venv"]
ENV PATH="/repo/my services/.venv/bin:$PATH"
