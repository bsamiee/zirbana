use core::iter;

use super::{Base, Crate, Dotnet, Images};

pub(super) struct Recipe {
    pub platform: &'static str,
    pub prelude: Option<String>,
    pub fetch: Option<&'static str>,
    pub install: Option<String>,
    pub mounts: &'static [&'static str],
    pub build: Option<String>,
    pub package: Option<String>,
    pub output: String,
    pub run: String,
}

pub(super) fn repo(path: &str) -> String { if path.is_empty() { "/repo".to_owned() } else { format!("/repo/{path}") } }

pub(super) fn recipe(base: &Base, images: &Images, folder: &str, app: &str, workdir: &str) -> Recipe {
    let shown = if app.is_empty() { "." } else { app };
    let none = Recipe { platform: "", prelude: None, fetch: None, install: None, mounts: &[], build: None, package: None, output: repo(folder), run: String::new() };
    match base {
        Base::Node(_) => Recipe {
            prelude: images.manager.map(|manager| format!("RUN npm install --global pnpm@{manager}")),
            fetch: Some("RUN --mount=type=cache,target=/store pnpm fetch --store-dir /store"),
            install: Some("RUN --mount=type=cache,target=/store pnpm install --offline --frozen-lockfile --store-dir /store".to_owned()),
            build: Some(format!("pnpm --filter ./{app} run --if-present build")),
            package: Some(if app.is_empty() {
                "RUN --mount=type=cache,target=/store pnpm prune --prod --offline --store-dir /store".to_owned()
            } else {
                format!("RUN pnpm --filter ./{app} --prod deploy /out")
            }),
            run: format!("WORKDIR /app\nCOPY --from=build {} .", if app.is_empty() { workdir } else { "/out" }),
            ..none
        },
        Base::Python(_) => Recipe {
            prelude: Some("ENV UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_PYTHON_INSTALL_DIR=/python UV_PYTHON_PREFERENCE=only-managed".to_owned()),
            install: Some(format!("RUN --mount=type=cache,target=/root/.cache/uv uv sync --project {shown} --frozen --no-install-workspace")),
            package: Some(format!("RUN --mount=type=cache,target=/root/.cache/uv uv sync --project {shown} --locked --no-editable --no-dev")),
            run: format!("COPY --from=build /python /python\nCOPY --from=build {workdir}/.venv {workdir}/.venv\nENV PATH={workdir}/.venv/bin:$PATH"),
            ..none
        },
        Base::Dotnet(Dotnet { project: _, build, cache: _, env: _ }) => Recipe {
            platform: "--platform=$BUILDPLATFORM ",
            prelude: Some("ARG TARGETARCH".to_owned()),
            install: Some(format!("RUN --mount=type=cache,target=/root/.nuget/packages dotnet restore {app} -a $TARGETARCH")),
            mounts: &["/root/.nuget/packages"],
            build: Some(format!("dotnet publish {app} -a $TARGETARCH --self-contained -o /out")),
            output: if build.is_some() { repo(folder) } else { "/out".to_owned() },
            run: if build.is_some() { format!("WORKDIR /app\nCOPY --from=build {} .", repo(folder)) } else { "WORKDIR /app\nCOPY --from=build /out .".to_owned() },
            ..none
        },
        Base::Rust(Crate { folder: _, bin, build, cache: _, env: _ }) => Recipe {
            mounts: &["/usr/local/cargo/registry", "/usr/local/cargo/git", "/target"],
            build: Some(
                iter::chain(["cargo", "install", "--path", shown, "--locked", "--root", "/out", "--target-dir", "/target"], bin.iter().flat_map(|bin| ["--bin", bin])).collect::<Vec<_>>().join(" "),
            ),
            run: if build.is_some() { format!("WORKDIR /app\nCOPY --from=build {} .", repo(folder)) } else { "COPY --from=build /out/bin/ /usr/local/bin/".to_owned() },
            ..none
        },
    }
}
