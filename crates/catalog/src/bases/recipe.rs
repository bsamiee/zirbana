//! What each base's build stage runs around the copies every base makes, and its final stage, by its package manager's own recipe.

use core::iter;

use serde::Deserialize;

use super::{Base, Crate, Dotnet};

/// The images a base's stages run on, by digest, as its pin file states them, with the version of the package manager its build stage
/// installs where its image holds none (DESIGN:820, decision 524).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Images {
    pub build: &'static str,
    pub run: &'static str,
    #[serde(default)]
    pub manager: Option<&'static str>,
}

/// What one base's build stage runs around the copies every base makes, and its final stage (DESIGN 09.1, each package manager's recipe).
pub(super) struct Recipe {
    /// Platform of its build stage, where its output is portable.
    pub platform: &'static str,
    /// Lines after its build stage's `FROM`.
    pub prelude: Option<String>,
    /// Step reading the lockfile alone, before any manifest.
    pub fetch: Option<&'static str>,
    /// Step installing from the lockfile and every manifest, before any source.
    pub install: Option<String>,
    /// Cache mounts of its build step.
    pub mounts: &'static [&'static str],
    /// Its own build, where an app states none.
    pub build: Option<String>,
    /// Step writing what its image takes, after the build.
    pub package: Option<String>,
    /// Folder of the build stage a `files` source serves a folder of.
    pub output: String,
    /// Lines of its final stage after `FROM`.
    pub run: String,
    /// Whether a member outside the closure takes an empty library, since Cargo refuses a member with no target (trial of this slice).
    pub stubbed: bool,
}

/// A path's text inside the build stage, which holds the repository at `/repo`.
pub(super) fn repo(path: &str) -> String { if path.is_empty() { "/repo".to_owned() } else { format!("/repo/{path}") } }

/// The recipe of `base` for the app at `folder` and `app`, its folder or project from the workspace's root, building in `workdir`.
pub(super) fn recipe(base: &Base, images: &Images, folder: &str, app: &str, workdir: &str) -> Recipe {
    let shown = if app.is_empty() { "." } else { app };
    let none = Recipe { platform: "", prelude: None, fetch: None, install: None, mounts: &[], build: None, package: None, output: repo(folder), run: String::new(), stubbed: false };
    match base {
        Base::Node(_) => Recipe {
            prelude: images.manager.map(|manager| format!("RUN npm install --global pnpm@{manager}")),
            fetch: Some("RUN --mount=type=cache,target=/store pnpm fetch --store-dir /store"),
            install: Some("RUN --mount=type=cache,target=/store pnpm install --offline --frozen-lockfile --store-dir /store".to_owned()),
            build: Some(format!("pnpm --filter ./{app} run --if-present build")),
            package: Some(format!("RUN pnpm --filter ./{app} --prod deploy /out")),
            run: "WORKDIR /app\nCOPY --from=build /out .".to_owned(),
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
            stubbed: true,
            ..none
        },
    }
}
