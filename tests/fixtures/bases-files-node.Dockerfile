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
COPY --from=src ["apps/docs/package.json", "/repo/apps/docs/package.json"]
RUN --mount=type=cache,target=/store pnpm install --offline --frozen-lockfile --store-dir /store
COPY --from=src ["apps/docs", "/repo/apps/docs"]
RUN install -D -m 0644 /dev/stdin /repo/apps/docs/zirbana/resources.ts <<'ZIRBANA'
export const resources = (): string => "docs";
ZIRBANA
RUN pnpm --filter ./apps/docs run --if-present build
FROM ghcr.io/static-web-server/static-web-server:2.44.3@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717
COPY --from=build ["/repo/apps/docs/dist", "/public"]
