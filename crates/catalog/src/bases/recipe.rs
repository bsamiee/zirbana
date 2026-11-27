use core::iter;
use std::borrow::Cow;
use std::path::Path;

use serde_json::Value;

use super::{Base, Crate, Dotnet, Images, REPO};

// --- [MODELS] --------------------------------------------------------------------------

pub(super) struct Recipe {
    pub platform: &'static str,
    pub prelude: Option<String>,
    pub fetch: Option<String>,
    pub install: Option<String>,
    pub mounts: &'static [&'static str],
    pub build: Option<String>,
    pub package: Option<String>,
    pub output: String,
    pub run: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn repo(path: &str) -> String { if path.is_empty() { format!("/{REPO}") } else { format!("/{REPO}/{path}") } }

pub(super) fn copied(stage: &str, from: &str, to: &str) -> String { format!("COPY --from={stage} [{}, {}]", Value::from(if from.is_empty() { "." } else { from }), Value::from(to)) }

#[expect(clippy::expect_used, reason = "A word holds no NUL: a definition's text and a manifest's name holding one are refused where read, and engine words and paths hold none")]
pub(super) fn quoted(word: &str) -> Cow<'_, str> { shlex::try_quote(word).expect("a word of a Dockerfile line holds no NUL") }

pub(super) fn recipe(base: &Base, images: &Images, folder: &str, app: &str, workdir: &str) -> Recipe {
    const OUT: &str = "/out";
    let cached =
        |mounts: &[&str], command: String| iter::once("RUN".to_owned()).chain(mounts.iter().map(|mount| format!("--mount=type=cache,target={mount}"))).chain([command]).collect::<Vec<_>>().join(" ");
    let packaged = |from: &str| format!("WORKDIR /app\n{}", copied("build", from, "."));
    let none = Recipe { platform: "", prelude: None, fetch: None, install: None, mounts: &[], build: None, package: None, output: repo(folder), run: String::new() };
    match base {
        Base::Node(_) => {
            const STORE: &str = "/store";
            let filter = quoted(&format!("./{app}")).into_owned();
            let package = if app.is_empty() { "pnpm prune --prod".to_owned() } else { format!("pnpm --filter {filter} --prod deploy {OUT}") };
            Recipe {
                prelude: images.manager.as_ref().map(|manager| format!("RUN npm install --global pnpm@{manager}")),
                fetch: Some(cached(&[STORE], format!("pnpm fetch --store-dir {STORE}"))),
                install: Some(cached(&[STORE], format!("pnpm install --offline --frozen-lockfile --store-dir {STORE}"))),
                build: Some(format!("pnpm --filter {filter} run --if-present build")),
                package: Some(cached(&[STORE], format!("{package} --offline --store-dir {STORE}"))),
                run: packaged(if app.is_empty() { workdir } else { OUT }),
                ..none
            }
        }
        Base::Python(_) => {
            const PYTHON: &str = "/python";
            const CACHE: &[&str] = &["/root/.cache/uv"];
            let project = quoted(if app.is_empty() { "." } else { app });
            let venv = format!("{workdir}/.venv");
            Recipe {
                prelude: Some(format!("ENV UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_PYTHON_INSTALL_DIR={PYTHON} UV_PYTHON_PREFERENCE=only-managed")),
                install: Some(cached(CACHE, format!("uv sync --project {project} --frozen --no-install-local"))),
                package: Some(cached(CACHE, format!("uv sync --project {project} --locked --no-editable --no-dev"))),
                run: [copied("build", PYTHON, PYTHON), copied("build", &venv, &venv), format!("ENV PATH=\"{}/bin:$PATH\"", venv.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$"))]
                    .join("\n"),
                ..none
            }
        }
        Base::Dotnet(Dotnet { project: _, build, cache: _, env: _ }) => {
            const PACKAGES: &[&str] = &["/root/.nuget/packages"];
            let output = if build.is_some() { repo(folder) } else { OUT.to_owned() };
            let (app, run) = (quoted(app), packaged(&output));
            Recipe {
                platform: "--platform=$BUILDPLATFORM ",
                prelude: Some("ARG TARGETARCH".to_owned()),
                install: Some(cached(PACKAGES, format!("dotnet restore {app} -a $TARGETARCH"))),
                mounts: PACKAGES,
                build: Some(format!("dotnet publish {app} -a $TARGETARCH --self-contained -o {OUT}")),
                output,
                run,
                ..none
            }
        }
        Base::Rust(Crate { folder: _, bin, build, cache: _, env: _ }) => {
            const BUILD_DIR: &str = "/target";
            let selected = match bin {
                Some(named) => format!("--bin {}", quoted(named)),
                None => "--bins".to_owned(),
            };
            let manifest = quoted(&Path::new(app).join("Cargo.toml").display().to_string()).into_owned();
            Recipe {
                prelude: Some(format!("ENV CARGO_BUILD_BUILD_DIR={BUILD_DIR}")),
                mounts: &["/usr/local/cargo/registry", "/usr/local/cargo/git", BUILD_DIR],
                build: Some(format!("cargo build --release --locked --manifest-path {manifest} --target-dir {OUT} {selected}")),
                package: build.is_none().then(|| format!("RUN find {OUT} -maxdepth 3 -path '*/release/*' -type f -perm -u+x -exec install -D -t {OUT}/bin {{}} +")),
                run: if build.is_some() { packaged(&repo(folder)) } else { copied("build", &format!("{OUT}/bin/"), "/usr/local/bin/") },
                ..none
            }
        }
    }
}
