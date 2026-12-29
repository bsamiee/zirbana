use core::iter;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use oci_spec::image::Digest;
use serde_json::Value;
use zirbana_registry::PinnedImage;

use crate::ecosystems::{Application, BaseImages, BuildInputs, EcosystemError, IMAGES, in_repository, install_packages, join, join_within};
use crate::image::identity;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const BUILD_CONTEXT: &str = "build-input";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Recipe {
    pub(crate) dockerfile: String,
    pub(crate) cross: bool,
    pub(crate) paths: BTreeSet<PathBuf>,
    pub(crate) placeholders: BTreeSet<String> = BTreeSet::new(),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Steps {
    pub(crate) native: bool = false,
    pub(crate) lockfile_only: bool = false,
    pub(crate) prelude: Option<String> = None,
    pub(crate) install: Option<String> = None,
    pub(crate) prepare: Option<String> = None,
    pub(crate) stores: &'static [&'static str] = &[],
    pub(crate) outputs: &'static [&'static str] = &[],
    pub(crate) build: String,
    pub(crate) package: Option<String> = None,
    pub(crate) output: Option<&'static str> = None,
    pub(crate) runtime: String,
}

impl Recipe {
    pub(crate) fn files(folder: &Path) -> Result<Self, EcosystemError> {
        let folder = join_within("", folder)?;
        let dockerfile = format!("{}\n", served(&IMAGES.static_web_server, BUILD_CONTEXT, &format!("/{folder}"), ""));
        Ok(Self { dockerfile, cross: true, paths: BTreeSet::from([PathBuf::from(folder)]), .. })
    }

    pub(crate) fn application<'path>(application: &Application, inputs: BuildInputs, paths: impl Iterator<Item = &'path Path>, static_folder: Option<&Path>) -> Result<Self, EcosystemError> {
        let Application { project, ecosystem, command, cache, arguments, secrets, packages, .. } = application;
        let paths = command.is_none().then(|| inputs.source_paths(paths));
        let BuildInputs { root, files, manifests, placeholders, images: BaseImages { builder, runtime }, package_manager, steps, .. } = inputs;
        let toolchain = (builder.digest.to_string(), package_manager.as_ref().map(ToString::to_string), &packages.builder);
        let stores = steps.stores.iter().map(|target| cache_mount(target, &identity(&(&toolchain, target)), false));
        let mounts = stores.chain(secrets.iter().map(|name| format!("--mount=type=secret,id={name},env={name},required=true"))).collect::<Vec<_>>();
        let run = |step: &str, kept: &[String]| format!("RUN {}", mounts.iter().chain(kept).map(String::as_str).chain([step]).format(" "));

        let stated = cache.iter().map(|path| Ok(in_repository(&join_within("", path)?)));
        let kept = stated.chain(steps.outputs.iter().map(|&target| Ok(target.to_owned()))).collect::<Result<BTreeSet<_>, EcosystemError>>()?;
        let numbered = kept.iter().enumerate().map(|(index, target)| {
            let scope = identity(&(project, &root, &toolchain, &steps.build, arguments, target));
            (format!("ARG {index}={}", escaped(target)), cache_mount(&format!("${index}"), &scope, true))
        });
        let (targets, outputs): (Vec<_>, Vec<_>) = numbered.unzip();

        let system = install_packages(&packages.runtime)?.map_or_default(|install| format!("RUN {install}\n"));
        let (package, last) = match static_folder {
            Some(folder) => {
                let output = match steps.output {
                    Some(built) => built.to_owned(),
                    None => in_repository(&join_within("", ecosystem.folder())?),
                };
                let runtime = match &application.images {
                    Some(_) => Ok(&runtime),
                    None if packages.runtime.is_empty() => Ok(&IMAGES.static_web_server),
                    None => Err(EcosystemError::StaticPackages),
                }?;
                (None, served(runtime, "build", &join(&output, &join_within("", folder)?), &system))
            }
            None => (steps.package, format!("FROM {}\n{system}{}", runtime.reference, steps.runtime)),
        };
        let native = if steps.native { "--platform=$BUILDPLATFORM " } else { "" };
        let instructions = iter::once(format!("FROM {native}{} AS build\nARG TARGETPLATFORM TARGETARCH\nENV SOURCE_DATE_EPOCH=315532800", builder.reference))
            .chain(install_packages(&packages.builder)?.map(|install| format!("RUN {install}")))
            .chain(steps.prelude)
            .chain([format!("WORKDIR {}", escaped(&in_repository(&root)))])
            .chain(steps.install.map(|step| {
                let early = files.iter().merge(manifests.iter().filter(|_| !steps.lockfile_only)).dedup();
                format!("{}\n{}", gather(BUILD_CONTEXT, "", early, &in_repository("")), run(&step, &[]))
            }))
            .chain([copy(BUILD_CONTEXT, "/", &in_repository(""))])
            .chain(steps.prepare.map(|step| run(&step, &[])))
            .chain(arguments.keys().map(|name| format!("ARG {name}")))
            .chain(targets)
            .chain([run(&steps.build, &outputs)])
            .chain(package.map(|step| run(&step, &[])))
            .chain([last]);
        let dockerfile = format!("{}\n", instructions.format("\n"));

        let (paths, placeholders) = match paths {
            Some(mut sources) => {
                sources.extend(files.into_iter().chain(manifests).map(PathBuf::from));
                (sources, placeholders)
            }
            None => (BTreeSet::from([PathBuf::new()]), BTreeSet::new()),
        };
        Ok(Self { dockerfile, cross: steps.native, paths, placeholders })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn gather<'path>(stage: &str, from: &str, paths: impl IntoIterator<Item = &'path String>, to: &str) -> String {
    let words = paths.into_iter().map(|path| pattern(&format!("{from}/./{path}"))).chain([escaped(&format!("{to}/"))]).map(Value::from);
    format!("COPY --parents --from={stage} [{}]", words.format(", \\\n  "))
}

fn served(image: &PinnedImage, stage: &str, folder: &str, system: &str) -> String { format!("FROM {}\n{system}{}", image.reference, copy(stage, folder, "/public")) }

pub(crate) fn packaged(from: &str) -> String { format!("WORKDIR /app\n{}", copy("build", from, ".")) }

pub(crate) fn copy(stage: &str, from: &str, to: &str) -> String { format!("COPY --from={stage} {}", exec_form([&*pattern(from), &*escaped(to)])) }

pub(crate) fn exec_form<'word>(words: impl IntoIterator<Item = &'word str>) -> String { words.into_iter().collect::<Value>().to_string() }

pub(crate) fn escaped(text: &str) -> String { text.chars().flat_map(|character| r#"\$"' "#.contains(character).then_some('\\').into_iter().chain([character])).collect() }

fn pattern(path: &str) -> String {
    let quoted = path.chars().format_with("", |character, write| match character {
        '*' | '?' | '\\' | '^' | '[' | '!' => write(&format_args!(r"[\{character}]")),
        literal => write(&literal),
    });
    escaped(&quoted.to_string())
}

pub(crate) fn cache_mount(target: &str, scope: &Digest, locked: bool) -> String {
    let sharing = if locked { ",sharing=locked" } else { "" };
    format!("--mount=type=cache,target={target},id={}-$TARGETPLATFORM{sharing}", scope.digest())
}
