use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use serde_json::Value;
use zirbana_document::{Base, Crate, Dotnet, Package, SOURCE};

use crate::closure::{Closure, stated};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const REPO: &str = "repo";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Build<'build> {
    Base { base: &'build Base, closure: &'build Closure, file: (&'build str, &'build str), served: Option<&'build Path> },
    Files { folder: &'build Path },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dockerfile {
    pub text: String,
    pub bases: BTreeSet<&'static str>,
}

pub(crate) struct Recipe {
    pub platform: Option<&'static str> = None,
    pub prelude: Option<String> = None,
    pub fetch: Option<String> = None,
    pub install: Option<String> = None,
    pub mounts: &'static [&'static str] = &[],
    pub build: Option<String> = None,
    pub package: Option<String> = None,
    pub output: String,
    pub run: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn dockerfile(image: &Build<'_>) -> Dockerfile {
    const FILE_SERVER: &str = "ghcr.io/static-web-server/static-web-server:2.44.3@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717";
    let written = |path: &str, text: &str| {
        let longest = text.lines().filter_map(|line| line.strip_prefix("ZIRBANA")).filter(|rest| rest.bytes().all(|byte| byte == b'_')).map(|rest| rest.len() + 1).max();
        let delimiter = format!("ZIRBANA{}", "_".repeat(longest.unwrap_or(0)));
        let ending = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
        format!("RUN install -D -m 0644 /dev/stdin {} <<'{delimiter}'\n{text}{ending}{delimiter}", quoted(path))
    };
    let assembled = |stage: Vec<String>, run: &str, last: String| {
        let lines = iter::once(format!("FROM scratch AS src\nARG {SOURCE}\nADD ${{{SOURCE}}} /")).chain(stage).chain([format!("FROM {run}"), last]).collect::<Vec<_>>();
        format!("{}\n", lines.join("\n"))
    };
    let (base, closure, (file, text), served) = match *image {
        Build::Files { folder } => {
            let text = assembled(Vec::new(), FILE_SERVER, copied("src", &stated(folder), "/public"));
            return Dockerfile { text, bases: BTreeSet::from([FILE_SERVER]) };
        }
        Build::Base { base, closure, file, served } => (base, closure, file, served),
    };
    let (path, own, cache, env) = match base {
        Base::Node(Package { folder, build, cache, env }) | Base::Python(Package { folder, build, cache, env }) | Base::Rust(Crate { folder, bin: _, build, cache, env }) =>
            (folder, build, cache, env),
        Base::Dotnet(Dotnet { project, build, cache, env }) => (project, build, cache, env),
    };
    let held = base.folder();
    let (images, workdir) = (&closure.images, repo(&closure.root));
    let normal = PathBuf::from(stated(path));
    #[expect(clippy::expect_used, reason = "A closure roots at its app's folder or a folder above it")]
    let app = normal.strip_prefix(&closure.root).expect("an app within its closure's root").display().to_string();
    let recipe = recipe(base, closure, &stated(&held), &app, &workdir);
    let listed = |paths: &BTreeSet<String>| paths.iter().map(|entry| copied("src", entry, &repo(entry))).collect::<Vec<_>>();
    let sources = if own.is_some() { vec![copied("src", ".", &repo(""))] } else { listed(&closure.sources) };
    let mounts = recipe.mounts.iter().map(|mount| (*mount).to_owned()).chain(cache.iter().map(|cache| repo(&stated(cache))));
    let mounts = mounts.map(|mount| format!("--mount=type=cache,target={}", quoted(&mount)));
    let stubs = closure.stubs.iter().map(|stub| written(&repo(stub), ""));
    let command = own.as_ref().map(|own| Value::from(own.iter().map(String::as_str).collect::<Vec<_>>()).to_string()).or(recipe.build);
    let (run, last) = match served {
        Some(served) => (FILE_SERVER, copied("build", &stated(&Path::new(&recipe.output).join(served)), "/public")),
        None => (images.run, recipe.run),
    };
    let from = match recipe.platform {
        Some(platform) => format!("FROM --platform={platform} {} AS build", images.build),
        None => format!("FROM {} AS build", images.build),
    };
    let stage = iter::once(from)
        .chain(recipe.prelude)
        .chain([format!("WORKDIR {workdir}")])
        .chain(listed(&closure.files))
        .chain(recipe.fetch)
        .chain(listed(&closure.manifests))
        .chain(stubs)
        .chain(recipe.install)
        .chain(sources)
        .chain([written(&repo(&stated(Path::new(file))), text)])
        .chain(env.keys().map(|name| format!("ARG {name}")))
        .chain(command.map(|command| iter::once("RUN".to_owned()).chain(mounts).chain([command]).collect::<Vec<_>>().join(" ")))
        .chain(recipe.package.filter(|_| served.is_none()));
    Dockerfile { text: assembled(stage.collect(), run, last), bases: BTreeSet::from([images.build, run]) }
}

#[must_use]
#[expect(clippy::expect_used, reason = "RFC 8785 bytes of text alone under keys a map holds once: `serde_jcs` refuses only a number it cannot write and a repeated key")]
pub fn rebuild(dockerfile: &str, env: &BTreeMap<String, String>, trees: &BTreeMap<String, String>) -> String {
    let hashed = serde_json::json!({ "dockerfile": dockerfile, "env": env, "trees": trees });
    hex::encode(Hash::hash(&serde_jcs::to_vec(&hashed).expect("a rebuild's hash over text alone")))
}

pub(crate) fn repo(path: &str) -> String { if path.is_empty() { format!("/{REPO}") } else { format!("/{REPO}/{path}") } }

pub(crate) fn copied(stage: &str, from: &str, to: &str) -> String { format!("COPY --from={stage} [{}, {}]", Value::from(if from.is_empty() { "." } else { from }), Value::from(to)) }

#[expect(clippy::expect_used, reason = "A word holds no NUL: a definition's text and a manifest's name holding one are refused where read, and engine words and paths hold none")]
pub(crate) fn quoted(word: &str) -> Cow<'_, str> { shlex::try_quote(word).expect("a word of a Dockerfile line holds no NUL") }

pub(crate) fn recipe(base: &Base, closure: &Closure, folder: &str, app: &str, workdir: &str) -> Recipe {
    const OUT: &str = "/out";
    let cached =
        |mounts: &[&str], command: String| iter::once("RUN".to_owned()).chain(mounts.iter().map(|mount| format!("--mount=type=cache,target={mount}"))).chain([command]).collect::<Vec<_>>().join(" ");
    let packaged = |from: &str| format!("WORKDIR /app\n{}", copied("build", from, "."));
    match base {
        Base::Node(_) => {
            const STORE: &str = "/store";
            const PNPM: &str = "/usr/local/lib/pnpm";
            let filter = quoted(&format!("./{app}")).into_owned();
            let package = if app.is_empty() { "pnpm prune --prod".to_owned() } else { format!("pnpm --filter {filter} --prod deploy {OUT}") };
            Recipe {
                prelude: closure.images.manager.as_ref().map(|manager| {
                    let release = format!("https://github.com/pnpm/pnpm/releases/download/v{manager}/pnpm-linux-${{TARGETARCH/amd64/x64}}.tar.gz");
                    format!("ARG TARGETARCH\nADD --unpack=true {release} {PNPM}/\nRUN ln -s {PNPM}/pnpm /usr/local/bin/pnpm")
                }),
                fetch: Some(cached(&[STORE], format!("pnpm fetch --store-dir {STORE}"))),
                install: Some(cached(&[STORE], format!("pnpm install --offline --frozen-lockfile --store-dir {STORE}"))),
                build: Some(format!("pnpm --filter {filter} run --if-present build")),
                package: Some(cached(&[STORE], format!("{package} --offline --store-dir {STORE}"))),
                output: repo(folder),
                run: packaged(if app.is_empty() { workdir } else { OUT }),
                ..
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
                output: repo(folder),
                run: iter::chain(
                    [copied("build", PYTHON, PYTHON), copied("build", &venv, &venv), format!("ENV PATH=\"{}/bin:$PATH\"", venv.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$"))],
                    (!closure.installed).then(|| packaged(&repo(folder))),
                )
                .collect::<Vec<_>>()
                .join("\n"),
                ..
            }
        }
        Base::Dotnet(Dotnet { project: _, build, cache: _, env: _ }) => {
            const PACKAGES: &[&str] = &["/root/.nuget/packages"];
            let output = if build.is_some() { repo(folder) } else { OUT.to_owned() };
            let (app, run) = (quoted(app), packaged(&output));
            Recipe {
                platform: Some("$BUILDPLATFORM"),
                prelude: Some("ARG TARGETARCH".to_owned()),
                install: Some(cached(PACKAGES, format!("dotnet restore {app} -a $TARGETARCH"))),
                mounts: PACKAGES,
                build: Some(format!("dotnet publish {app} -a $TARGETARCH --self-contained -o {OUT}")),
                output,
                run,
                ..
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
                output: repo(folder),
                run: if build.is_some() { packaged(&repo(folder)) } else { copied("build", &format!("{OUT}/bin/"), "/usr/local/bin/") },
                ..
            }
        }
    }
}
