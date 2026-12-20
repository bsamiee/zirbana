use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use serde::Serialize;
use serde_json::Value;
use zirbana_document::application::source::{Base, Crate, Dotnet, Package};

use crate::closure::{Closure, join_within, spell_path};
use crate::error::ImageError;
use crate::snapshot::Snapshot;
use crate::solve::hash;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const REPO: &str = "repo";
pub(crate) const BUILD_INPUT: &str = "build-input";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Build<'build> {
    Base { base: &'build Base, closure: &'build Closure, file: Option<(&'build str, &'build str)>, served: Option<&'build Path> },
    Files { folder: &'build Path, file: Option<(&'build str, &'build str)> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dockerfile {
    pub text: String,
    pub builder_images: Vec<Reference>,
    pub target_images: Vec<Reference>,
}

impl Dockerfile {
    #[must_use]
    #[expect(clippy::expect_used, reason = "a build identity consists of canonical text, maps, and validated platform values")]
    pub fn identity(&self, env: &BTreeMap<String, String>, snapshot: &Snapshot, builder: &Platform, target: &Platform) -> Digest {
        #[derive(Serialize)]
        struct Inputs<'build> {
            dockerfile: &'build str,
            builder_images: &'build [Reference],
            target_images: &'build [Reference],
            env: &'build BTreeMap<String, String>,
            tree: String,
            revision: Option<String>,
            epoch: i64,
            prefix: &'build [u8],
            submodules: bool,
            builder: &'build Platform,
            target: &'build Platform,
        }
        let inputs = Inputs {
            dockerfile: &self.text,
            builder_images: &self.builder_images,
            target_images: &self.target_images,
            env,
            tree: snapshot.tree.to_string(),
            revision: snapshot.revision.map(|revision| revision.to_string()),
            epoch: snapshot.epoch.as_second(),
            prefix: snapshot.prefix.as_os_str().as_encoded_bytes(),
            submodules: snapshot.submodules,
            builder,
            target,
        };
        hash(&serde_jcs::to_vec(&inputs).expect("serializable build inputs"))
    }
}

struct Recipe {
    native: bool = false,
    prelude: Option<String> = None,
    install: Option<String> = None,
    mounts: &'static [&'static str] = &[],
    build: Option<String> = None,
    package: Option<String> = None,
    output: String,
    run: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Build<'_> {
    #[must_use]
    pub fn inputs(&self) -> BTreeSet<PathBuf> {
        match self {
            Self::Files { folder, file: _ } => BTreeSet::from([PathBuf::from(spell_path(folder))]),
            Self::Base { base, closure, .. } => {
                let custom = match base {
                    Base::Node(Package { build, .. }) | Base::Python(Package { build, .. }) | Base::Rust(Crate { build, .. }) | Base::Dotnet(Dotnet { build, .. }) => build,
                };
                match custom {
                    Some(_) => BTreeSet::from([PathBuf::new()]),
                    None => closure.files.iter().chain(&closure.manifests).chain(&closure.sources).map(PathBuf::from).collect(),
                }
            }
        }
    }
}

impl TryFrom<&Build<'_>> for Dockerfile {
    type Error = ImageError;

    fn try_from(value: &Build<'_>) -> Result<Self, Self::Error> {
        const FILE_SERVER: &str = crate::closure::IMAGES.static_web_server;
        const OUT: &str = "/out";
        let pinned = |reference: &str| reference.parse::<Reference>().map_err(|source| ImageError::Reference { image: reference.to_owned(), source });
        let cached = |mounts: &[&str], command: String| iter::once("RUN".to_owned()).chain(mounts.iter().copied().map(cache_mount)).chain([command]).join(" ");
        let packaged = |from: &str| format!("WORKDIR /app\n{}", copy("build", from, "."));
        let write_source = |path: &str, text: &str| literal_file(text, |delimiter| format!("RUN install -D -m 0644 /dev/stdin {} <<'{delimiter}'", quote(path)));
        match *value {
            Build::Files { folder, file } => {
                const PUBLIC: &str = "/public";
                const RESOURCE: &str = "/resource";
                let folder = join_within("", &spell_path(folder))?;
                let generated = file
                    .map(|(path, text)| {
                        let path = PathBuf::from(join_within("", path)?);
                        let relative = path.strip_prefix(&folder).ok().filter(|path| !path.as_os_str().is_empty()).ok_or_else(|| ImageError::Escapes { path: path.clone() })?;
                        let destination = Path::new(PUBLIC).join(relative);
                        let written = literal_file(text, |delimiter| format!("COPY --chmod=0644 <<'{delimiter}' {RESOURCE}"));
                        Ok::<_, ImageError>((
                            format!("FROM scratch AS generated\n{written}"),
                            copy("generated", RESOURCE, destination.to_str().ok_or_else(|| ImageError::NonUtf8Path { path: destination.clone() })?),
                        ))
                    })
                    .transpose()?;
                let output = copy("src", &folder, PUBLIC);
                let (stage, output) = match generated {
                    Some((stage, written)) => (Some(stage), format!("{output}\n{written}")),
                    None => (None, output),
                };
                let text = assembled(stage, FILE_SERVER, output);
                Ok(Self { text, builder_images: Vec::new(), target_images: vec![pinned(FILE_SERVER)?] })
            }
            Build::Base { base, closure, file, served } => {
                let (path, own, cache, env) = match base {
                    Base::Node(Package { folder, build, cache, env }) | Base::Python(Package { folder, build, cache, env }) | Base::Rust(Crate { folder, bin: _, build, cache, env }) =>
                        (folder, build, cache, env),
                    Base::Dotnet(Dotnet { project, build, cache, env }) => (project, build, cache, env),
                };
                let held = base.folder();
                let (images, workdir) = (&closure.images, in_repo(&closure.root));
                let normal = PathBuf::from(spell_path(path));
                let app = normal.strip_prefix(&closure.root).map_err(|_| ImageError::Unlisted { folder: normal.clone(), root: PathBuf::from(&closure.root) })?.display().to_string();
                let (folder, app, workdir) = (spell_path(&held), app.as_str(), workdir.as_str());
                let recipe = match base {
                    Base::Node(_) => {
                        const STORE: &str = "/store";
                        let filter = if app.is_empty() { ".".to_owned() } else { quote(&format!("./{app}")).into_owned() };
                        let standalone = app.is_empty() && !closure.files.contains(&Path::new(&closure.root).join("pnpm-workspace.yaml").display().to_string());
                        let package = if standalone { "pnpm prune --prod".to_owned() } else { format!("pnpm --filter {filter} --prod deploy {OUT}") };
                        Recipe {
                            prelude: closure.images.manager.as_ref().map(|manager| format!("ENV PNPM_CONFIG_VIRTUAL_STORE_TYPE=project\nRUN npm install --global pnpm@{manager}")),
                            install: Some(cached(&[STORE], format!("pnpm install --prefer-offline --frozen-lockfile --store-dir {STORE}"))),
                            build: Some(format!("pnpm --filter {filter} run --if-present build")),
                            package: Some(cached(&[STORE], format!("{package} --prefer-offline --store-dir {STORE}"))),
                            output: in_repo(&folder),
                            run: packaged(if standalone { workdir } else { OUT }),
                            ..
                        }
                    }
                    Base::Python(_) => {
                        const PYTHON: &str = "/python";
                        const CACHE: &[&str] = &["/root/.cache/uv"];
                        let project = quote(if app.is_empty() { "." } else { app });
                        let venv = format!("{workdir}/.venv");
                        Recipe {
                            prelude: Some(format!("ENV UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_PYTHON_INSTALL_DIR={PYTHON} UV_PYTHON_PREFERENCE=only-managed")),
                            install: Some(cached(CACHE, format!("uv sync --project {project} --frozen --no-install-local"))),
                            package: Some(cached(CACHE, format!("uv sync --project {project} --locked --no-editable --no-dev"))),
                            output: in_repo(&folder),
                            run: iter::chain(
                                [copy("build", PYTHON, PYTHON), copy("build", &venv, &venv), format!("ENV PATH=\"{}/bin:$PATH\"", venv.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$"))],
                                (!closure.installed).then(|| packaged(&in_repo(&folder))),
                            )
                            .join("\n"),
                            ..
                        }
                    }
                    Base::Dotnet(Dotnet { project: _, build, cache: _, env: _ }) => {
                        const PACKAGES: &[&str] = &["/root/.nuget/packages"];
                        let output = if build.is_some() { in_repo(&folder) } else { OUT.to_owned() };
                        let (app, run) = (quote(app), packaged(&output));
                        Recipe {
                            native: true,
                            prelude: Some("ARG TARGETARCH".to_owned()),
                            install: Some(cached(
                                PACKAGES,
                                match build {
                                    Some(_) => format!("dotnet restore {app} -a $TARGETARCH"),
                                    None => format!("dotnet restore {app} -a $TARGETARCH -p:SelfContained=true"),
                                },
                            )),
                            mounts: PACKAGES,
                            build: Some(format!("dotnet publish {app} -a $TARGETARCH --self-contained -o {OUT}")),
                            output,
                            run,
                            ..
                        }
                    }
                    Base::Rust(Crate { folder: _, bin, build, cache: _, env: _ }) => {
                        const BUILD_DIR: &str = "/target";
                        let selected = bin.as_ref().map_or_else(String::new, |named| format!(" --bin {}", quote(named)));
                        let package = quote(if app.is_empty() { "." } else { app });
                        Recipe {
                            prelude: Some(format!("ENV CARGO_BUILD_BUILD_DIR={BUILD_DIR}")),
                            mounts: &["/usr/local/cargo/registry", "/usr/local/cargo/git", BUILD_DIR],
                            build: Some(format!("cargo install --locked --no-track --path {package} --root {OUT} --target-dir {OUT}/target{selected}")),
                            output: in_repo(&folder),
                            run: if build.is_some() { packaged(&in_repo(&folder)) } else { copy("build", &format!("{OUT}/bin/"), "/usr/local/bin/") },
                            ..
                        }
                    }
                };
                let staging = |entry: &String| copy("src", entry, &in_repo(entry));
                let sources = match own {
                    Some(_) => Either::Left(iter::once(copy("src", ".", &in_repo("")))),
                    None => Either::Right(closure.sources.iter().map(staging)),
                };
                let mounts = recipe.mounts.iter().copied().map(str::to_owned).chain(cache.iter().map(|cache| in_repo(&spell_path(cache)))).unique().map(|mount| cache_mount(&mount));
                let stubs = closure.stubs.iter().map(|stub| write_source(&in_repo(stub), ""));
                let refreshed = format!("find /{REPO} -type f -exec touch -- {{}} +");
                let command = match (base, own.as_ref()) {
                    (Base::Rust(_), Some(args)) => {
                        let script = format!(r#"{refreshed} && exec "$@""#);
                        Some(Value::from(iter::chain(["sh", "-c", &script, "sh"], args.iter().map(String::as_str)).collect::<Vec<_>>()).to_string())
                    }
                    (Base::Rust(_), None) => recipe.build.map(|command| format!("{refreshed} && {command}")),
                    (_, Some(args)) => Some(Value::from(args.iter().map(String::as_str).collect::<Vec<_>>()).to_string()),
                    (_, None) => recipe.build,
                };
                let generated = file
                    .map(|(written, text)| {
                        let within = join_within("", written)?;
                        (!within.is_empty()).then_some((within, text)).ok_or_else(|| ImageError::Escapes { path: PathBuf::from(written) })
                    })
                    .transpose()?;
                let (run, last) = match served {
                    Some(relative) => {
                        let within = join_within("", &spell_path(relative))?;
                        (FILE_SERVER, copy("build", &spell_path(&Path::new(&recipe.output).join(within)), "/public"))
                    }
                    None => (images.run, recipe.run),
                };
                let from = if recipe.native { format!("FROM --platform=$BUILDPLATFORM {} AS build", images.build) } else { format!("FROM {} AS build", images.build) };
                let stage = iter::once(from)
                    .chain(recipe.prelude)
                    .chain([format!("WORKDIR {workdir}")])
                    .chain(closure.files.iter().chain(&closure.manifests).map(staging))
                    .chain(stubs)
                    .chain(recipe.install)
                    .chain(sources)
                    .chain(generated.map(|(written, text)| write_source(&in_repo(&written), text)))
                    .chain(env.keys().map(|name| format!("ARG {name}")))
                    .chain(command.map(|command| iter::once("RUN".to_owned()).chain(mounts).chain([command]).join(" ")))
                    .chain(recipe.package.filter(|_| served.is_none()));
                let builder_images = recipe.native.then(|| pinned(images.build)).transpose()?.into_iter().collect();
                let target_images = iter::chain((!recipe.native).then_some(images.build), [run]).unique().map(pinned).collect::<Result<_, _>>()?;
                Ok(Self { text: assembled(stage, run, last), builder_images, target_images })
            }
        }
    }
}

fn assembled(stage: impl IntoIterator<Item = String>, run: &str, last: String) -> String {
    let lines = iter::once(format!("FROM scratch AS src\nCOPY --from={BUILD_INPUT} . /")).chain(stage).chain([format!("FROM {run}"), last]);
    format!("{}\n", lines.format("\n"))
}

fn cache_mount(target: &str) -> String {
    if target.chars().any(|character| character.is_whitespace() || matches!(character, ',' | '"' | '\'' | '\\' | '$')) {
        let escaped = target.replace('\\', r"\\").replace('$', r"\$").replace('\'', r"\'").replace('"', r#"\"""#);
        format!(r#"--mount=type=cache,"target={escaped}""#)
    } else {
        format!("--mount=type=cache,target={target}")
    }
}

fn literal_file(text: &str, instruction: impl FnOnce(&str) -> String) -> String {
    let longest = text.lines().filter_map(|line| line.strip_prefix("ZIRBANA")).filter(|rest| rest.bytes().all(|byte| byte == b'_')).map(|rest| rest.len() + 1).max();
    let delimiter = format!("ZIRBANA{}", "_".repeat(longest.unwrap_or(0)));
    let ending = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    format!("{}\n{text}{ending}{delimiter}", instruction(&delimiter))
}

pub(crate) fn in_repo(path: &str) -> String { if path.is_empty() { format!("/{REPO}") } else { format!("/{REPO}/{path}") } }

fn copy(stage: &str, from: &str, to: &str) -> String { format!("COPY --from={stage} [{}, {}]", Value::from(if from.is_empty() { "." } else { from }), Value::from(to)) }

#[expect(clippy::expect_used, reason = "A word holds no NUL: a definition's text and a manifest's name holding one are refused where read, and engine words and paths hold none")]
pub(crate) fn quote(word: &str) -> Cow<'_, str> { shlex::try_quote(word).expect("a word of a Dockerfile line holds no NUL") }
