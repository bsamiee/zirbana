use core::cmp::Reverse;
use core::{iter, slice};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, NormalizeError, Path, PathBuf};

use jsonc_parser::ParseOptions;
use serde::Deserialize;
use serde_json::Value;
use serde_with::{OneOrMany, serde_as};
use zirbana_document::Strict;

use crate::CodegenError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Usage {
    Files,
    Exclude,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const MANIFEST: &str = "package.json";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(from = "Option<String>")]
enum Root {
    #[default]
    Kept,
    Unset,
    At(String),
}

impl From<Option<String>> for Root {
    fn from(value: Option<String>) -> Self { value.map_or(Self::Unset, Self::At) }
}

#[derive(Debug, Deserialize)]
struct Options {
    #[serde(default, rename = "rootDir")]
    root: Root,
}

#[serde_as]
#[derive(Default, Deserialize)]
struct Stated {
    #[serde_as(as = "Option<OneOrMany<_>>")]
    extends: Option<Vec<String>>,
    #[serde(rename = "compilerOptions")]
    options: Option<Options>,
    include: Option<Vec<String>>,
    files: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
}

#[serde_as]
#[derive(Deserialize)]
#[serde(untagged)]
enum Target {
    Absent,
    Path(String),
    Listed(Vec<Self>),
    Keyed(#[serde_as(as = "serde_with::Map<_, _>")] Vec<(String, Self)>),
}

#[derive(Deserialize)]
struct Manifest {
    exports: Option<Target>,
    tsconfig: Option<String>,
}

#[derive(Debug)]
struct Package {
    root: PathBuf,
    spec: PathBuf,
}

#[derive(Debug)]
enum Resolution {
    Paths(Vec<PathBuf>),
    Packages { subpath: String, packages: Vec<Package> },
}

#[derive(Debug)]
pub struct Extends {
    spelled: String,
    resolution: Resolution,
}

impl Extends {
    pub fn manifests(&self) -> impl Iterator<Item = PathBuf> {
        let packages = match &self.resolution {
            Resolution::Paths(_) => &[][..],
            Resolution::Packages { subpath: _, packages } => packages,
        };
        packages.iter().flat_map(|Package { root, spec }| iter::chain([root.join(MANIFEST)], (spec != root).then(|| spec.join(MANIFEST))))
    }

    #[must_use]
    pub fn candidates(&self, manifests: &BTreeMap<PathBuf, String>) -> Vec<PathBuf> {
        fn located(Package { root, spec }: &Package, subpath: &str, manifests: &BTreeMap<PathBuf, String>) -> Vec<PathBuf> {
            let manifest = |folder: &Path| manifests.get(&folder.join(MANIFEST)).map(|text| zirbana_document::read::<Manifest>(text.as_bytes()));
            let field = match manifest(spec) {
                Some(Ok(Manifest { exports: _, tsconfig: Some(field) })) => Some(spec.join(field)),
                Some(Ok(Manifest { exports: _, tsconfig: None }) | Err(serde_path_to_error::Error { .. })) | None => None,
            };
            let found = match manifest(root) {
                Some(Ok(Manifest { exports: Some(exports), tsconfig: _ })) => exported(&exports, subpath).iter().map(|target| root.join(target)).collect::<Vec<_>>(),
                Some(Ok(Manifest { exports: None, tsconfig: _ }) | Err(serde_path_to_error::Error { .. })) | None =>
                    iter::chain([configured(spec)], field).chain([spec.join("tsconfig.json")]).collect(),
            };
            let normalized = found.into_iter().map(|candidate| match candidate.normalize_lexically() {
                Ok(normalized) => normalized,
                Err(NormalizeError { .. }) => candidate,
            });
            normalized.collect()
        }

        match &self.resolution {
            Resolution::Paths(paths) => paths.clone(),
            Resolution::Packages { subpath, packages } => packages.iter().flat_map(|package| located(package, subpath, manifests)).collect(),
        }
    }
}

#[derive(Debug)]
pub struct Config {
    at: PathBuf,
    extends: Vec<Extends>,
    options: Option<Options>,
    include: Option<Vec<String>>,
    files: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
}

impl Config {
    pub fn projects(folder: &Path, names: impl IntoIterator<Item: AsRef<OsStr>>) -> impl Iterator<Item = PathBuf> {
        let project = |entry: &OsStr| entry.as_encoded_bytes().starts_with(b"tsconfig") && Path::new(entry).extension() == Some(OsStr::new("json"));
        names.into_iter().filter(move |entry| project(entry.as_ref())).map(move |entry| folder.join(entry.as_ref()))
    }

    pub fn read(at: PathBuf, text: &str) -> Result<Self, CodegenError> {
        fn packaged(at: &Path, within: &Path, slashed: &str) -> Result<Resolution, CodegenError> {
            let scoped = slashed.starts_with('@');
            let (name, rest) = match &slashed.splitn(if scoped { 3 } else { 2 }, '/').collect::<Vec<_>>() {
                [scope, name, rest] if scoped => (format!("{scope}/{name}"), Some(*rest)),
                [name, rest] if !scoped => ((*name).to_owned(), Some(*rest)),
                [..] => (slashed.to_owned(), None),
            };
            let subpath = rest.map_or_else(|| ".".to_owned(), |rest| format!("./{rest}"));
            let folders = within.ancestors().filter(|ancestor| ancestor.file_name().is_none_or(|folder| folder != "node_modules"));
            let packages =
                folders.map(|folder| folder.join("node_modules")).map(|folder| Ok::<_, CodegenError>(Package { root: normal(at, folder.join(&name))?, spec: normal(at, folder.join(slashed))? }));
            Ok(Resolution::Packages { subpath, packages: packages.collect::<Result<Vec<_>, _>>()? })
        }

        const JSONC: ParseOptions = ParseOptions {
            allow_comments: true,
            allow_trailing_commas: true,
            allow_loose_object_property_names: false,
            allow_missing_commas: false,
            allow_single_quoted_strings: false,
            allow_hexadecimal_numbers: false,
            allow_unary_plus_numbers: false,
            allow_bare_decimal_point_numbers: false,
            allow_non_finite_numbers: false,
            allow_extended_string_escapes: false,
        };
        let value = jsonc_parser::parse_to_serde_value::<Value>(text, &JSONC).map_err(|source| CodegenError::Text { config: at.clone(), source })?;
        let stated = serde_path_to_error::deserialize::<_, Option<Stated>>(Strict(value));
        let stated = stated.map_err(|source| CodegenError::Options { config: at.clone(), source })?;
        let Stated { extends, options, include, files, exclude } = stated.unwrap_or_default();
        let within = at.with_file_name("");
        let resolved = |spelled: String| -> Result<Extends, CodegenError> {
            let slashed = spelled.replace('\\', "/");
            let parts = Path::new(&slashed).components().take(2).collect::<Vec<_>>();
            let resolution = match &parts {
                [] => Resolution::Paths(Vec::new()),
                [Component::Prefix(_) | Component::RootDir, ..] | [Component::CurDir | Component::ParentDir, _, ..] => {
                    let named = normal(&at, within.join(&slashed))?;
                    let added = (!json(&named)).then(|| named.with_added_extension("json"));
                    Resolution::Paths(iter::chain([named], added).collect())
                }
                [Component::CurDir | Component::ParentDir] => {
                    let named = normal(&at, within.join(&slashed))?;
                    let file = named.file_name().map(|_| configured(&named));
                    Resolution::Paths(iter::chain(file, [named.join("tsconfig.json")]).collect())
                }
                [Component::Normal(_), ..] => packaged(&at, &within, &slashed)?,
            };
            Ok(Extends { spelled, resolution })
        };
        let extends = extends.into_iter().flatten().map(resolved).collect::<Result<Vec<_>, _>>()?;
        Ok(Self { at, extends, options, include, files, exclude })
    }

    pub fn extended(&self) -> impl Iterator<Item = &Extends> { self.extends.iter() }
}

struct Project {
    include: Option<Vec<PathBuf>>,
    files: Option<Vec<PathBuf>>,
    exclude: Option<Vec<PathBuf>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn json(named: &Path) -> bool { named.extension().is_some_and(|extension| extension == "json") }

fn configured(named: &Path) -> PathBuf { if json(named) { named.to_owned() } else { named.with_added_extension("json") } }

fn normal(at: &Path, path: PathBuf) -> Result<PathBuf, CodegenError> { path.normalize_lexically().map_err(|source| CodegenError::Above { config: at.to_owned(), path, source }) }

fn exported<'target>(exports: &'target Target, subpath: &'target str) -> Vec<String> {
    fn targets(target: &Target, middle: &str) -> Vec<String> {
        let segment = |segment: &str| !(matches!(segment, "" | "." | "..") || segment.eq_ignore_ascii_case("node_modules"));
        match target {
            Target::Absent => Vec::new(),
            Target::Path(path) => {
                let inside = path.strip_prefix("./").is_some_and(|rest| rest.split('/').all(segment));
                inside.then(|| path.replace('*', middle)).into_iter().collect()
            }
            Target::Listed(items) => items.iter().flat_map(|item| targets(item, middle)).collect(),
            Target::Keyed(conditions) => {
                let accepted = conditions.iter().filter(|(condition, _)| matches!(condition, "node" | "require" | "types" | "default"));
                accepted.flat_map(|(_, inner)| targets(inner, middle)).collect()
            }
        }
    }

    let keyed = match exports {
        Target::Keyed(entries) if entries.first().is_some_and(|(key, _)| key.starts_with('.')) => Some(entries.as_slice()),
        Target::Absent | Target::Path(_) | Target::Listed(_) | Target::Keyed(_) => None,
    };
    let exact = match keyed {
        Some(entries) => entries.iter().find(|(key, _)| key == subpath && !key.contains('*')).map(|(_, target)| (target, "")),
        None => (subpath == ".").then_some((exports, "")),
    };
    let patterned = keyed.into_iter().flatten().filter_map(|(key, target)| {
        let (before, after) = key.split_once('*').filter(|(_, after)| !after.contains('*'))?;
        let middle = subpath.strip_prefix(before)?.strip_suffix(after).filter(|middle| !middle.is_empty())?;
        Some(((before.len(), key.len()), (target, middle)))
    });
    let chosen = exact.or_else(|| patterned.max_by_key(|(rank, _)| *rank).map(|(_, chosen)| chosen));
    chosen.map_or_default(|(target, middle)| targets(target, middle))
}

fn parts(path: &Path) -> Vec<&[u8]> { path.components().map(|component| component.as_os_str().as_encoded_bytes()).collect() }

fn fits(pattern: &Path, target: &Path, usage: Usage) -> bool {
    fn matched(globs: &[&[u8]], file: &[&[u8]], mode: Usage) -> bool {
        fn fitted(glob: &[u8], part: &[u8]) -> bool {
            match (glob, part) {
                ([], []) => true,
                ([b'*', rest @ ..], _) => fitted(rest, part) || matches!(part, [_, after @ ..] if fitted(glob, after)),
                ([b'?', rest @ ..], [_, after @ ..]) => {
                    let continued = after.iter().take_while(|&&byte| byte & 0b1100_0000 == 0b1000_0000).count();
                    fitted(rest, after.get(continued..).unwrap_or_default())
                }
                ([wanted, rest @ ..], [found, after @ ..]) => wanted == found && fitted(rest, after),
                ([_, ..], []) | ([], [_, ..]) => false,
            }
        }

        const PACKAGES: [&[u8]; 3] = [b"node_modules", b"bower_components", b"jspm_packages"];
        let guarded = matches!(mode, Usage::Files);
        let package = |part: &[u8]| guarded && PACKAGES.iter().any(move |listed| part.eq_ignore_ascii_case(listed));
        let hidden = |part: &[u8]| guarded && part.first() == Some(&b'.');
        match (globs, file) {
            (_, []) => globs.iter().all(|&glob| matches!(glob, b"**")),
            ([], [_, ..]) => !guarded,
            ([b"**", rest @ ..], [part, tail @ ..]) => matched(rest, file, mode) || (!(hidden(part) || package(part)) && matched(globs, tail, mode)),
            ([glob, rest @ ..], [part, tail @ ..]) if !glob.iter().any(|byte| b"*?".contains(byte)) => glob == part && matched(rest, tail, mode),
            ([glob, rest @ ..], [part, tail @ ..]) => {
                let starred = matches!(glob.first(), Some(b'*' | b'?'));
                !(package(part) || (starred && hidden(part))) && fitted(glob, part) && matched(rest, tail, mode)
            }
        }
    }

    let components = parts(pattern);
    let implicit = components.last().is_some_and(|last| !last.iter().any(|byte| b".*?".contains(byte)));
    let spread: &[&[u8]] = if implicit { &[b"**", b"*"] } else { &[] };
    match (&components, usage) {
        ([.., b"**"], Usage::Files) => false,
        ([..], Usage::Files | Usage::Exclude) => matched(&[components.as_slice(), spread].concat(), &parts(target), usage),
    }
}

fn resolve_entry(normal: &Path, declared: &Config, spelled: &str) -> Result<PathBuf, CodegenError> {
    let spelled = spelled.replace('\\', "/");
    let within = declared.at.parent().unwrap_or(normal);
    let configured = spelled.strip_prefix("${configDir}").map(|rest| normal.join(rest.trim_start_matches('/')));
    let path = configured.unwrap_or_else(|| within.join(&spelled));
    path.normalize_lexically().map_err(|source| CodegenError::Above { config: declared.at.clone(), path, source })
}

fn resolve_project<'map>(
    normal: &Path,
    at: &'map PathBuf,
    config: &'map Config,
    configs: &'map BTreeMap<PathBuf, Config>,
    manifests: &BTreeMap<PathBuf, String>,
) -> Result<(&'map PathBuf, PathBuf, Project), CodegenError> {
    fn chained<'map>(config: &'map Config, configs: &'map BTreeMap<PathBuf, Config>, manifests: &BTreeMap<PathBuf, String>, seen: &[&'map Path]) -> Result<Vec<&'map Config>, CodegenError> {
        let bases = config.extends.iter().map(|extends| {
            let unresolved = || CodegenError::Unresolved { config: config.at.clone(), extends: extends.spelled.clone() };
            let (at, extended) = extends.candidates(manifests).iter().find_map(|candidate| configs.get_key_value(candidate)).ok_or_else(unresolved)?;
            (!seen.contains(&at.as_path())).ok_or_else(|| CodegenError::Circular { config: at.clone() })?;
            chained(extended, configs, manifests, &[seen, slice::from_ref(&at.as_path())].concat())
        });
        let bases = bases.collect::<Result<Vec<_>, _>>()?;
        Ok(iter::chain(bases.into_iter().flatten(), [config]).collect())
    }

    let chain = chained(config, configs, manifests, &[at.as_path()])?;
    let last = |field: fn(&Config) -> Option<&Vec<String>>| {
        let stated = chain.iter().rev().find_map(|declared| field(declared).map(move |items| (declared, items)));
        stated.map(|(declared, items)| items.iter().map(|spelled| resolve_entry(normal, declared, spelled)).collect::<Result<Vec<_>, _>>()).transpose()
    };
    let root = chain.iter().rev().find_map(|declared| match declared.options.as_ref().map(|options| &options.root) {
        None | Some(Root::Kept) => None,
        Some(Root::Unset) => Some(None),
        Some(Root::At(spelled)) => Some(Some((declared, spelled))),
    });
    let root = root.flatten().map(|(declared, spelled)| resolve_entry(normal, declared, spelled)).transpose()?;
    let include = last(|stated| stated.include.as_ref())?;
    let files = last(|stated| stated.files.as_ref())?;
    let exclude = last(|stated| stated.exclude.as_ref())?;
    Ok((at, root.unwrap_or_else(|| normal.to_path_buf()), Project { include, files, exclude }))
}

pub fn path(folder: &Path, configs: &BTreeMap<PathBuf, Config>, manifests: &BTreeMap<PathBuf, String>) -> Result<PathBuf, CodegenError> {
    let normal = folder.normalize_lexically().map_err(|source| CodegenError::Above { config: folder.to_owned(), path: folder.to_owned(), source })?;
    let file = |root: &Path| root.join("zirbana/resources.ts");
    let everything = [normal.join("**/*")];
    let holds = |project: &Project, target: &Path| {
        let include: &[PathBuf] = match (&project.include, &project.files) {
            (Some(stated), _) => stated,
            (None, Some(_)) => &[],
            (None, None) => &everything,
        };
        let listed = project.files.iter().flatten().any(move |stated| stated == target);
        let included = include.iter().any(move |pattern| fits(pattern, target, Usage::Files));
        listed || (included && !project.exclude.iter().flatten().any(move |pattern| fits(pattern, target, Usage::Exclude)))
    };
    let names = configs.keys().filter(|config| config.parent() == Some(folder)).filter_map(|config| config.file_name());
    let projects = Config::projects(folder, names).filter_map(|config| configs.get_key_value(&config)).map(|(at, config)| resolve_project(&normal, at, config, configs, manifests));
    let projects = projects.collect::<Result<Vec<_>, CodegenError>>()?;
    let entered = |project: &Project, root: &Path| {
        let single = |entry: &&PathBuf| {
            let wild = entry.as_os_str().as_encoded_bytes().iter().any(|byte| b"*?".contains(byte));
            entry.file_name().is_some_and(|name| name.as_encoded_bytes().contains(&b'.')) && !wild
        };
        iter::chain(project.files.iter().flatten(), project.include.iter().flatten().filter(single)).any(move |entry| entry.starts_with(root))
    };
    let counts = |root: &Path, project: &Project| root.starts_with(&normal) && (holds(project, &file(root)) || entered(project, root));
    let counted = projects.iter().filter(|(_, root, project)| counts(root, project)).map(|(_, root, _)| root);
    let place = counted.min_by_key(|root| Reverse(root.components().count())).unwrap_or(&normal);
    let refused = projects.iter().find(|(_, root, project)| (counts(root, project) || holds(project, &file(place))) && !place.starts_with(root));
    match refused {
        Some((config, root, _)) => Err(CodegenError::Roots { config: (*config).clone(), root: root.clone(), place: place.clone() }),
        None => Ok(file(place)),
    }
}
