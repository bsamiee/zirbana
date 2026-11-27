FROM scratch AS src
ARG SOURCE
ADD ${SOURCE} /
FROM public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5 AS build
RUN npm install --global pnpm@12.23.0
WORKDIR /repo
COPY --from=src ["package.json", "/repo/package.json"]
COPY --from=src ["pnpm-lock.yaml", "/repo/pnpm-lock.yaml"]
COPY --from=src ["pnpm-workspace.yaml", "/repo/pnpm-workspace.yaml"]
RUN --mount=type=cache,target=/store pnpm fetch --store-dir /store
COPY --from=src ["apps/portfolio/package.json", "/repo/apps/portfolio/package.json"]
COPY --from=src ["packages/ui/package.json", "/repo/packages/ui/package.json"]
COPY --from=src ["packages/unrelated/package.json", "/repo/packages/unrelated/package.json"]
RUN --mount=type=cache,target=/store pnpm install --offline --frozen-lockfile --store-dir /store
COPY --from=src [".", "/repo"]
RUN install -D -m 0644 /dev/stdin /repo/apps/portfolio/zirbana/resources.ts <<'ZIRBANA_'
// A line the delimiter would end:
ZIRBANA
ZIRBANA_
ARG API_URL
ARG ASSET_HOST
RUN --mount=type=cache,target=/repo/.cache --mount=type=cache,target=/repo/apps/portfolio/.next/cache ["pnpm","run","bundle"]
RUN --mount=type=cache,target=/store pnpm --filter ./apps/portfolio --prod deploy /out --offline --store-dir /store
FROM public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5
WORKDIR /app
COPY --from=build ["/out", "."]
