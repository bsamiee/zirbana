use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use cargo_lock::Lockfile;
use cargo_toml::{AbstractFilesystem, Dependency, Manifest, OptionalFile, Package, SemVer, Value};
use globset::{GlobBuilder, GlobSet};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;

use crate::dockerfile::Instruction;
use crate::ecosystems::recipe::{DEPENDENCIES, Inputs, Purpose, Reaction, Recipe, Step, Toolchain, folders_from_build, from_build, shell};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, FileRole, IMAGES, Language, Project, Reading, closure, folder, in_repository, join, join_within, parse, patterns, table};
use crate::variables::{Variable, VariableName, arguments};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "Cargo.toml";
const LOCKFILE: &str = "Cargo.lock";
const SETTINGS: [&str; 2] = [".cargo/config.toml", ".cargo/config"];
const PINS: [&str; 2] = ["rust-toolchain.toml", "rust-toolchain"];

const FETCH: &str = r#"cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')""#;
const SAVED: &str = "/saved";
const STUBS: &str = "/tmp/stubs";
const TARGET: &str = "/target";

pub(super) static LANGUAGE: Language = Language {
    projects: &[MANIFEST],
    roles: LazyLock::new(|| patterns([(FileRole::Dependency, [MANIFEST, LOCKFILE].into_iter().chain(SETTINGS).chain(PINS).collect()), (FileRole::Source, vec!["*.rs"])])),
    runnable,
    read: |project| Ok(Reading::Recipe(Box::new(read(project)?))),
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MANIFESTS]

struct Folder<'files> {
    path: &'files str,
    files: &'files BTreeMap<String, Vec<u8>>,
}

impl Folder<'_> {
    fn manifest(&self) -> Result<Manifest, EcosystemError> {
        let path = join(self.path, MANIFEST);
        let mut manifest = table::<Manifest>(&path, self.files)?;
        manifest.package.iter_mut().for_each(|package| (package.autobenches, package.autoexamples, package.autotests) = (false, false, false));
        manifest.complete_from_abstract_filesystem::<Value, _>(self, None).map_err(EcosystemError::malformed(path))?;
        Ok(manifest)
    }
}

impl AbstractFilesystem for Folder<'_> {
    fn file_names_in(&self, folder: &str) -> io::Result<HashSet<Box<str>>> {
        let folder = join(&join(self.path, folder), "");
        let inside = self.files.range(folder.clone()..).map_while(|(path, _)| path.strip_prefix(&folder)?.split('/').next());
        Ok(inside.map(Box::from).collect())
    }

    fn parse_root_workspace(&self, stated: Option<&Path>) -> Result<(Manifest, PathBuf), cargo_toml::Error> {
        let above = iter::successors(Some(PathBuf::from("..")), |up| Some(up.join("..")));
        let places = stated.map_or(Either::Left(above), |place| Either::Right(iter::once(place.to_owned())));
        let mut manifests = places.map_while(|place| Some((join_within(self.path, &place).ok()?, place)));
        let workspace = manifests.find_map(|(folder, place)| Some((table::<Manifest>(&join(&folder, MANIFEST), self.files).ok().filter(|manifest| manifest.workspace.is_some())?, place)));
        workspace.ok_or(cargo_toml::Error::Other("no manifest above it declares a workspace"))
    }
}

// --- [CRATES]

struct Crate {
    name: String,
    version: Option<SemVer>,
    targets: BTreeSet<String>,
    linked: BTreeSet<String>,
    local: BTreeSet<String>,
}

impl Crate {
    fn read(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<Self>, EcosystemError> {
        let Manifest { package, lib, bin, bench, example, test, dependencies, build_dependencies, dev_dependencies, target, .. } = Folder { path, files }.manifest()?;
        let Some(Package { name, version, build, .. }) = package else { return Ok(None) };
        let named = [("src/bin", bin), ("benches", bench), ("examples", example), ("tests", test)].into_iter().flat_map(|(place, targets)| {
            let files = move |name: String| vec![format!("{place}/{name}.rs"), format!("{place}/{name}/main.rs")];
            targets.into_iter().flat_map(move |target| target.path.map_or_else(|| target.name.map_or_default(files), |path| vec![path]))
        });
        let script = build.as_ref().and_then(OptionalFile::as_path).map(|script| script.display().to_string());
        let targets = lib.and_then(|library| library.path).into_iter().chain(script).chain(["src/main.rs".to_owned()]).chain(named);

        let linked = target.values().flat_map(|platform| [&platform.dependencies, &platform.build_dependencies]);
        let linked = linked.chain([&dependencies, &build_dependencies]).flatten().collect::<Vec<_>>();
        let tested = target.values().map(|platform| &platform.dev_dependencies).chain([&dev_dependencies]).flatten();
        Ok(Some(Self {
            name,
            version: version.into(),
            targets: targets.filter_map(|file| join_within(path, file).ok()).filter(|file| files.contains_key(file)).collect(),
            linked: linked.iter().map(|(name, dependency)| dependency.package().unwrap_or(name).to_owned()).collect(),
            local: linked.into_iter().chain(tested).filter_map(|(_, dependency)| located(path, dependency)).collect(),
        }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<(Application, Option<NEVec<String>>)>, EcosystemError> {
    let place = folder(path);
    let Manifest { package, bin, .. } = Folder { path: place, files }.manifest()?;
    let Some(Package { name, default_run, .. }) = package else { return Ok(None) };
    let programs = bin.into_iter().filter_map(|program| program.name).collect::<BTreeSet<_>>();
    let binary = default_run.filter(|name| programs.contains(name)).or_else(|| programs.into_iter().exactly_one().ok());
    Ok(binary.map(|binary| (Application { project: name, ecosystem: Ecosystem::Rust { folder: PathBuf::from(place), binary: Some(binary) }, .. }, None)))
}

// --- [CRATES]

fn declared(Project { root, files, .. }: &Project<'_>, configured: &[(&str, Manifest)]) -> Result<BTreeMap<String, Crate>, EcosystemError> {
    let workspace = configured.first().and_then(|(_, manifest)| manifest.workspace.as_ref());
    let [members, exclude] = workspace.map_or_default(|workspace| [workspace.members.as_slice(), &workspace.exclude]);
    let excluded = exclude.iter().map(|path| join_within(root, path)).collect::<Result<Vec<_>, _>>()?;
    let patterns = members.iter().filter_map(|member| join_within(&globset::escape(root), join(member, MANIFEST)).ok()).map(|pattern| GlobBuilder::new(&pattern).literal_separator(true).build());
    let patterns = patterns.collect::<Result<Vec<_>, _>>().and_then(GlobSet::new).map_err(EcosystemError::malformed(join(root, MANIFEST)))?;
    let matched = files.keys().filter(|path| patterns.is_match(path) && !excluded.iter().any(|at| Path::new(path).starts_with(at))).map(|path| folder(path).to_owned());
    let named = members.iter().filter_map(|member| join_within(root, member).ok());
    #[expect(deprecated, reason = "Cargo still builds a project with `[replace]`")]
    let patches = configured.iter().flat_map(|(from, manifest)| manifest.patch.values().chain([&manifest.replace]).flatten().filter_map(move |(_, dependency)| located(from, dependency)));

    let start = iter::once(root.clone()).chain(named).chain(matched).chain(patches);
    let crates = closure(start, |folder| Crate::read(folder, files), |member| member.iter().flatten().flat_map(|member| member.local.clone()).collect::<Vec<_>>());
    crates.into_iter().filter_map(|(folder, member)| Some(member.transpose()?.map(|member| (folder, member)))).collect()
}

fn linked<'read>(project: &Project<'_>, lockfile: &Lockfile, crates: &'read BTreeMap<String, Crate>) -> Result<BTreeMap<&'read str, &'read Crate>, EcosystemError> {
    let packages = lockfile.packages.iter().map(|package| (cargo_lock::Dependency::from(package), package)).collect::<BTreeMap<_, _>>();
    let local = packages.iter().filter(|(_, package)| package.source.is_none()).map(|(id, package)| {
        let declared = crates.iter().find(|(_, member)| member.name == package.name.as_str() && member.version.as_ref() == Some(&package.version));
        let (folder, member) = declared.ok_or_else(|| EcosystemError::malformed(project.lockfile)(format!("no manifest it leads to declares `{id}`")))?;
        Ok((id, (folder.as_str(), member)))
    });
    let local = local.collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
    let app = local.iter().find(|(_, (folder, _))| *folder == project.path).map(|(&id, _)| id).ok_or_else(|| project.unlisted())?;
    let required_by = |id: &&cargo_lock::Dependency| {
        let used = packages.get(*id).into_iter().flat_map(|package| &package.dependencies);
        used.filter(|used| local.get(id).is_none_or(|(_, user)| user.linked.contains(used.name.as_str()))).collect::<Vec<_>>()
    };
    Ok(closure([app], required_by, Vec::clone).keys().filter_map(|id| local.get(id).copied()).collect())
}

fn located(from: &str, dependency: &Dependency) -> Option<String> { join_within(from, dependency.detail()?.path.as_deref()?).ok() }

// --- [RECIPE]

fn read(project: Project<'_>) -> Result<Recipe, EcosystemError> {
    const PROGRAM: &[u8] = b"#![allow(dead_code, missing_docs, unused_crate_dependencies)]\nfn main() {}\n";
    const ANY_CRATE: &str = r#"grep -qv '\.rs$' /tmp/changed && find "$repository" -xdev -name '*.rs'
find "$repository" -xdev -name '*.rs' -exec grep -l '^ *\(async \)*fn main' {} +"#;
    const SAME_CRATE: &str = r#"grep -v '\.rs$' /tmp/changed | while IFS= read -r path; do
  until [ -e "$path/Cargo.toml" ] || [ "$path" = "$repository" ]; do path=${path%/*}; done
  printf '%s\n' "$path"
done | sort -u | tr '\n' '\0' | xargs -0r -I{} find {} -xdev -name '*.rs'"#;
    let (project, ()) = project.locked(&[&[(LOCKFILE, ())]])?;
    let lockfile = parse(project.lockfile, project.files, str::parse::<Lockfile>)?;
    let Project { application, root, files, purpose, .. } = &project;
    let [pins, settings] = [PINS, SETTINGS].map(|names| project.above(root, &names).map(str::to_owned).collect::<BTreeSet<_>>());
    let manifest = join(root, MANIFEST);
    let configured = iter::once((root.as_str(), &manifest)).chain(settings.iter().map(|path| (folder(folder(path)), path)));
    let configured = configured.map(|(from, path)| Ok((from, table::<Manifest>(path, files)?))).collect::<Result<Vec<_>, EcosystemError>>()?;
    let crates = declared(&project, &configured)?;
    let linked = linked(&project, &lockfile, &crates)?;
    let folders = linked.keys().map(|&folder| folder.to_owned()).collect::<BTreeSet<_>>();

    let manifests = crates.keys().flat_map(|folder| project.above(folder, &[MANIFEST])).chain([project.lockfile]).map(str::to_owned);
    let programs = crates.values().flat_map(|member| &member.targets).map(|path| (path.clone(), PROGRAM.to_vec()));
    let manifests = Inputs { paths: manifests.chain(pins.iter().chain(&settings).cloned()).collect(), texts: programs.collect(), .. };
    let (profile, affected) = if *purpose == Purpose::Release { ("release", ANY_CRATE) } else { ("dev", SAME_CRATE) };
    let reloads = *purpose == Purpose::Development(Reaction::Reload);
    let toolchain = Toolchain::new(&project, project.images(|| Ok([&IMAGES.rust, &IMAGES.debian]))?, None, (!reloads).then_some("/cargo").as_slice())?;
    let declares_debug = configured.iter().filter_map(|(_, manifest)| manifest.profile.dev.as_ref()).any(|profile| profile.debug.is_some());
    let line_tables = (*purpose != Purpose::Release && !declares_debug).then_some(("CARGO_PROFILE_DEV_DEBUG", "line-tables-only"));
    let variables = [("CARGO_BUILD_BUILD_DIR", TARGET), ("CARGO_HOME", "/cargo"), ("CARGO_INSTALL_ROOT", "/usr/local/cargo")];
    let variables = Instruction::environment(variables.into_iter().chain(line_tables).chain(reloads.then_some(("CARGO_TARGET_DIR", TARGET))));
    let pinned = (!pins.is_empty()).then(|| [Instruction::copy_parts(None, &format!("/{DEPENDENCIES}"), &pins, &in_repository("")), toolchain.run("rustup toolchain install")]);

    let place = in_repository(&project.path);
    let binary = if let Ecosystem::Rust { binary, .. } = &application.ecosystem { binary.as_deref() } else { None };
    let install = |root: &'static str| {
        let options = ["cargo", "install", "--locked", "--no-track", "--profile", profile, "--path", &place, "--root", root, "--target-dir", TARGET];
        options.into_iter().chain(binary.into_iter().flat_map(|name| ["--bin", name]))
    };
    let compile = |command: Vec<String>, base: Option<&'static str>| {
        let inputs = project.sources(&linked.values().flat_map(|member| &member.targets).chain(&folders).cloned().collect(), crates.keys().map(String::as_str))?;
        Ok::<_, EcosystemError>(Step { inputs, instructions: toolchain.compile(command, [(TARGET.to_owned(), base)], affected) })
    };
    let (dependencies, build, files) = match (project.command(), purpose) {
        (_, Purpose::Development(Reaction::Reload)) => {
            let beside = files.keys().filter(|file| folder(file) == root);
            (vec![toolchain.run(FETCH)], Step { inputs: project.sources(&crates.keys().chain(beside).cloned().collect(), [])?, .. }, None)
        }
        (Some(command), _) => (Vec::new(), compile(command, None)?, Some(vec![from_build(&place, &place)])),
        (None, _) => {
            let build = compile(install("/out").map(str::to_owned).collect(), Some(SAVED))?;
            let programs = from_build("/out/bin/", "/usr/local/bin/");
            let read_at_runtime = (*purpose != Purpose::Release).then(|| folders_from_build(&folders));
            (third_party(&lockfile, &application.variables, &toolchain, install(STUBS))?, build, Some(iter::once(programs).chain(read_at_runtime).collect()))
        }
    };
    Ok(Recipe {
        setup: iter::once(variables).chain(pinned.into_iter().flatten()).collect(),
        dependencies: Step { inputs: manifests, instructions: dependencies },
        build,
        toolchain,
        environment: project.authorities("/etc/ssl/certs/ca-certificates.crt").into_iter().collect(),
        files,
        ..
    })
}

fn third_party<'word>(lockfile: &Lockfile, variables: &BTreeMap<VariableName, Variable>, toolchain: &Toolchain, install: impl Iterator<Item = &'word str>) -> Result<Vec<Instruction>, EcosystemError> {
    let is_read_by_cargo = |name: &VariableName| ["CARGO_", "RUST"].iter().any(|prefix| AsRef::<str>::as_ref(name).starts_with(prefix));
    let settings = arguments(variables).filter(|&(name, _)| is_read_by_cargo(name)).map(|(name, value)| (name.clone(), value.to_owned())).collect::<BTreeMap<_, _>>();
    let links_local = lockfile.packages.iter().filter(|package| package.source.is_some()).flat_map(|package| &package.dependencies).any(|used| used.source.is_none());
    let past_failures = (links_local || settings.len() < arguments(variables).count()).then_some("--keep-going");
    let install = shlex::try_join(install.chain(past_failures).chain(["--message-format", "json-render-diagnostics"]))?;
    let units = format!("grep -vF path+file: | grep -Eo '[0-9a-f]{{16}}' | sort -u > units && rm -rf {STUBS}");
    let save = format!(r"find . \( ! -type d -o -empty \) | grep -Ff units | tar -cf - -T - | tar -xf - -C {SAVED}");
    let compile = shell(&format!("{FETCH} && mkdir {SAVED} && {install} | {{ cd {TARGET} && {units} && {save}; }}"));
    Ok(toolchain.with(settings, BTreeMap::from([(TARGET.to_owned(), None)])).build(&compile))
}
