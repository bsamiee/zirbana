FROM scratch AS src
ARG SOURCE
ADD ${SOURCE} /
FROM public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5 AS build
RUN npm install --global pnpm@12.23.0
WORKDIR /repo
COPY --from=src ["package.json", "/repo/package.json"]
COPY --from=src ["pnpm-lock.yaml", "/repo/pnpm-lock.yaml"]
RUN --mount=type=cache,target=/store pnpm fetch --store-dir /store
RUN --mount=type=cache,target=/store pnpm install --offline --frozen-lockfile --store-dir /store
COPY --from=src [".", "/repo"]
RUN install -D -m 0644 /dev/stdin /repo/zirbana/resources.ts <<'ZIRBANA'
export const resources = (): string => "solo";
ZIRBANA
RUN pnpm --filter ./ run --if-present build
RUN --mount=type=cache,target=/store pnpm prune --prod --offline --store-dir /store
FROM public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5
WORKDIR /app
COPY --from=build ["/repo", "."]
