FROM scratch AS src
ARG SOURCE
ADD ${SOURCE} /
FROM public.ecr.aws/docker/library/rust:1.100.0-slim-trixie@sha256:3b199fd6db7d709274df56565b8f4003f9e30d7bfcff9d53148c86053b7855e2 AS build
WORKDIR /repo
COPY --from=src ["Cargo.lock", "/repo/Cargo.lock"]
COPY --from=src ["Cargo.toml", "/repo/Cargo.toml"]
COPY --from=src ["apps/tiler/Cargo.toml", "/repo/apps/tiler/Cargo.toml"]
COPY --from=src ["crates/geo/Cargo.toml", "/repo/crates/geo/Cargo.toml"]
COPY --from=src ["crates/other/Cargo.toml", "/repo/crates/other/Cargo.toml"]
COPY <<'ZIRBANA' /repo/crates/other/src/lib.rs
ZIRBANA
COPY --from=src ["apps/tiler", "/repo/apps/tiler"]
COPY --from=src ["crates/geo", "/repo/crates/geo"]
COPY <<'ZIRBANA' /repo/apps/tiler/src/backend/mod.rs
pub const PROOF: u8 = 7;
ZIRBANA
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git --mount=type=cache,target=/target cargo install --path apps/tiler --locked --root /out --target-dir /target --bin tiler
FROM public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
COPY --from=build /out/bin/ /usr/local/bin/
