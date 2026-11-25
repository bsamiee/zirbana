//! The bases an app's image is built on (slice S8 of `docs/research/phase-07-plan.md`): the closure of an app in its workspace as its
//! manifests and lockfile state it or its tool lists it, the images its toolchain fields choose, the multi-stage Dockerfile the engine
//! generates for each base, and the hash that decides a rebuild, each expected value written from `DESIGN.md` sections 09.1 and 09.2,
//! decisions 344, 350, and 524, the pin files, `global.json`'s matching rules, and the recipes and tool output trials 14, 28, and 29 ran.

use core::cell::RefCell;
use core::error::Error;
use core::pin::pin;
use core::task::{Context, Poll, Waker};
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::StripPrefixError;

use cargo_metadata::MetadataCommand;
use nodejs_semver::{Range, SemverError, Version};
use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_catalog::{Base, Build, Closure, ClosureError, Crate, Dotnet, Evaluation, Images, Package, Roll, closure, dockerfile, rebuild};
use zirbana_types::Key;

/// What a closure's reading fails at here: the catalog's refusal, a command the reading of a base that runs none asked for, or a wait.
#[derive(Debug, thiserror::Error)]
enum Read {
    #[error(transparent)]
    Closure(#[from] ClosureError),
    #[error("a reading of a base that runs no command ran one")]
    Ran,
    #[error("a reading waited, where each command here is answered at once")]
    Waited,
}

/// What `reading` gives, every command of which this file answers at once, so its first poll holds it.
fn polled(reading: impl Future<Output = Result<Closure, Read>>) -> Result<Closure, Read> {
    match pin!(reading).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(read) => read,
        Poll::Pending => Err(Read::Waited),
    }
}

/// The closure of `base` in `snapshot`, where no command of its tool runs.
fn read(base: &Base, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, Read> { polled(closure(base, snapshot, async |_: Evaluation<'_>| Err(Read::Ran))) }

/// A Node package folder with nothing of its build stated.
fn node(folder: &str) -> Base { Base::Node(package(folder)) }

/// The final image of the `python` and `rust` pins.
const DEBIAN: &str = "public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0";

/// The newest Node pin, the one a workspace stating no Node version takes.
const NODE26: Images = Images {
    version: [26, 13, 1],
    build: "public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5",
    run: "public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5",
    manager: Some("12.23.0"),
};

/// The one Rust pin.
const RUST: Images = Images {
    version: [1, 100, 0],
    build: "public.ecr.aws/docker/library/rust:1.100.0-slim-trixie@sha256:3b199fd6db7d709274df56565b8f4003f9e30d7bfcff9d53148c86053b7855e2",
    run: DEBIAN,
    manager: None,
};

/// The one uv pin.
const UV: Images =
    Images { version: [0, 13, 10], build: "ghcr.io/astral-sh/uv:0.13.10-trixie-slim@sha256:8b48445a9a356d395bc87d0cc15d6a65e91e67424562f6de9fdcd6205ac3f040", run: DEBIAN, manager: None };

/// A pnpm workspace as a snapshot holds it, each root file and manifest by its path: an app reaching a package that reaches another as a
/// development dependency, and a package that reaches the app's dependency in turn.
fn workspace() -> BTreeMap<String, Vec<u8>> {
    // The lockfile of the pnpm workspace below, as pnpm 12.23.0 wrote it for a root `package.json` naming `pnpm@12.23.0`: its own version's
    // document first, its packages left out here, then the workspace's.
    const LOCKFILE: &str = "---
lockfileVersion: '9.0'

importers:

  .:
    configDependencies: {}
    packageManagerDependencies:
      pnpm:
        specifier: 12.23.0
        version: 12.23.0

---
lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:

  .: {}

  apps/portfolio:
    dependencies:
      '@studio/ui':
        specifier: workspace:*
        version: link:../../packages/ui

  packages/tokens: {}

  packages/ui:
    devDependencies:
      '@studio/tokens':
        specifier: workspace:^
        version: link:../tokens

  packages/unrelated:
    dependencies:
      '@studio/ui':
        specifier: workspace:*
        version: link:../ui
";
    let files = [
        ("package.json", r#"{ "name": "studio", "private": true, "packageManager": "pnpm@12.23.0" }"#),
        ("pnpm-workspace.yaml", "packages:\n  - apps/*\n  - packages/*\n"),
        ("pnpm-lock.yaml", LOCKFILE),
        ("apps/portfolio/package.json", r#"{ "name": "portfolio", "version": "1.0.0", "scripts": { "build": "node build.js" }, "dependencies": { "@studio/ui": "workspace:*" } }"#),
        ("packages/ui/package.json", r#"{ "name": "@studio/ui", "version": "1.0.0", "devDependencies": { "@studio/tokens": "workspace:^" } }"#),
        ("packages/tokens/package.json", r#"{ "name": "@studio/tokens", "version": "1.0.0" }"#),
        ("packages/unrelated/package.json", r#"{ "name": "@studio/unrelated", "version": "1.0.0", "dependencies": { "@studio/ui": "workspace:*" } }"#),
    ];
    files.into_iter().map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).collect()
}

/// A closure of a workspace at `root` on `images` from its parts, with no stub.
fn closure_of<const F: usize, const M: usize, const S: usize>(root: &str, files: [&str; F], manifests: [&str; M], sources: [&str; S], images: Images) -> Closure {
    let set = |paths: &[&str]| paths.iter().map(|path| (*path).to_owned()).collect();
    Closure { root: root.to_owned(), files: set(&files), manifests: set(&manifests), sources: set(&sources), stubs: BTreeSet::new(), images }
}

#[test]
fn pnpm_closure_follows_workspace_links_through_dev_dependencies_and_leaves_dependents_out() -> Result<(), Box<dyn Error>> {
    let mut snapshot = workspace();
    snapshot.insert("patches/left-pad@1.3.0.patch".to_owned(), b"--- a\n".to_vec());
    snapshot.insert(".npmrc".to_owned(), b"auto-install-peers=true\n".to_vec());
    let read = read(&node("./apps/portfolio"), &snapshot)?;
    let manifests = ["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json"];
    let files = [".npmrc", "package.json", "patches", "pnpm-lock.yaml", "pnpm-workspace.yaml"];
    let expected = closure_of("", files, manifests, ["apps/portfolio", "packages/tokens", "packages/ui"], NODE26);
    assert_eq!(read, expected, "pnpm's `{{./apps/portfolio}}...` lists these three, on the newest Node, since no package states `engines`");
    Ok(())
}

#[test]
fn pnpm_closure_of_a_workspace_below_the_root_reads_its_own_lockfile() -> Result<(), Box<dyn Error>> {
    let snapshot = workspace().into_iter().map(|(path, bytes)| (format!("web/{path}"), bytes)).collect();
    let read = read(&node("web/packages/ui"), &snapshot)?;
    let manifests = ["web/apps/portfolio/package.json", "web/packages/tokens/package.json", "web/packages/ui/package.json", "web/packages/unrelated/package.json"];
    let files = ["web/package.json", "web/pnpm-lock.yaml", "web/pnpm-workspace.yaml"];
    assert_eq!(read, closure_of("web", files, manifests, ["web/packages/tokens", "web/packages/ui"], NODE26));
    Ok(())
}

/// A lone package, which pnpm locks as the one importer `.` with no workspace file.
fn lone() -> BTreeMap<String, Vec<u8>> {
    let lockfile = "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .: {}\n";
    BTreeMap::from([("package.json".to_owned(), br#"{ "name": "solo", "version": "1.0.0" }"#.to_vec()), ("pnpm-lock.yaml".to_owned(), lockfile.as_bytes().to_vec())])
}

#[test]
fn pnpm_closure_of_a_package_at_its_workspaces_root_is_the_whole_workspace() -> Result<(), Box<dyn Error>> {
    let manifests = ["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json"];
    let rooted = closure_of("", ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"], manifests, [""], NODE26);
    assert_eq!(read(&node("./"), &workspace())?, rooted, "the root importer `.` links nothing, and its folder holds every member");
    assert_eq!(read(&node("."), &lone())?, closure_of("", ["package.json", "pnpm-lock.yaml"], [], [""], NODE26), "a lone package is its lockfile's one importer");
    Ok(())
}

#[test]
fn pnpm_closure_of_a_folder_no_importer_names_is_refused() {
    let refused = read(&node("./apps/blog"), &workspace());
    assert_matches!(&refused, Err(Read::Closure(ClosureError::Unlisted { folder, root })) if folder == "apps/blog" && root.is_empty());
}

#[test]
fn pnpm_closure_with_no_lockfile_at_or_above_the_folder_is_refused() {
    let snapshot = workspace().into_iter().filter(|(path, _)| path != "pnpm-lock.yaml").collect();
    let refused = read(&node("./apps/portfolio"), &snapshot);
    assert_matches!(&refused, Err(Read::Closure(ClosureError::Unlocked { folder, lockfile: "pnpm-lock.yaml" })) if folder == "apps/portfolio");
}

#[rstest]
#[case::the_apps_range("^24", "{}", [24, 22, 3])]
#[case::the_workspaces_where_the_app_states_none("", r#"{ "node": "22.x" }"#, [22, 23, 5])]
#[case::the_apps_over_the_workspaces("<26", r#"{ "node": ">=26" }"#, [24, 22, 3])]
#[case::the_newest_a_range_admits(">=22 <27", "{}", [26, 13, 1])]
fn node_of_a_pnpm_app_is_the_newest_pin_its_engines_admit(#[case] app: &str, #[case] workspace_engines: &str, #[case] version: [u64; 3]) -> Result<(), Box<dyn Error>> {
    let mut snapshot = workspace();
    let engines = if app.is_empty() { String::new() } else { format!(r#", "engines": {{ "node": "{app}" }}"#) };
    snapshot.insert("apps/portfolio/package.json".to_owned(), format!(r#"{{ "name": "portfolio", "version": "1.0.0"{engines} }}"#).into_bytes());
    snapshot.insert("package.json".to_owned(), format!(r#"{{ "name": "studio", "private": true, "engines": {workspace_engines} }}"#).into_bytes());
    let images = read(&node("./apps/portfolio"), &snapshot)?.images;
    let shown = version.map(|part| part.to_string()).join(".");
    assert_eq!(images.version, version, "the catalog pins Node 26.13.1, 24.22.3, and 22.23.5");
    assert!(images.build.starts_with(&format!("public.ecr.aws/docker/library/node:{shown}-slim@sha256:")), "{images:?} runs Node {shown}");
    Ok(())
}

#[test]
fn node_no_pin_admits_is_refused_at_the_package_stating_it() {
    let mut snapshot = workspace();
    snapshot.insert("apps/portfolio/package.json".to_owned(), br#"{ "name": "portfolio", "engines": { "node": ">=27" } }"#.to_vec());
    let refused = read(&node("./apps/portfolio"), &snapshot);
    let stated = Range::parse(">=27");
    assert_matches!(&refused, Err(Read::Closure(ClosureError::Unpinned { path, range })) if path == "apps/portfolio/package.json" && Ok(range) == stated.as_ref());
}

/// A Cargo workspace: an app reaching a member through `workspace = true`, that member reaching a crate outside every member glob as a
/// dev-dependency, a member nothing reaches, and a member glob's folder the workspace excludes.
const CARGO: [(&str, &str); 9] = [
    ("Cargo.toml", "[workspace]\nmembers = [\"apps/*\", \"crates/*\"]\nexclude = [\"crates/legacy\"]\nresolver = \"3\"\n\n[workspace.dependencies]\ngeo = { path = \"crates/geo\" }\n"),
    ("Cargo.lock", "version = 4\n"),
    ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.100.0\"\n"),
    ("apps/tiler/Cargo.toml", "[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ngeo.workspace = true\nserde = \"1\"\n"),
    ("crates/geo/Cargo.toml", "[package]\nname = \"geo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[target.'cfg(unix)'.dev-dependencies]\ntestkit = { path = \"../../tools/testkit\" }\n"),
    ("crates/other/Cargo.toml", "[package]\nname = \"other\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ngeo = { path = \"../geo\" }\n"),
    ("crates/legacy/Cargo.toml", "[package]\nname = \"legacy\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n"),
    ("tools/testkit/Cargo.toml", "[package]\nname = \"testkit\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    ("README.md", "Not a manifest\n"),
];

/// The Cargo workspace as a snapshot holds it.
fn crates() -> BTreeMap<String, Vec<u8>> { CARGO.into_iter().map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).collect() }

/// A crate of `CARGO` by its folder.
fn crate_(folder: &str) -> Base { Base::Rust(Crate { folder: folder.to_owned(), bin: None, build: None, cache: Vec::new(), env: BTreeMap::new() }) }

#[test]
fn cargo_closure_follows_path_dependencies_of_every_kind_and_lists_every_member() -> Result<(), Box<dyn Error>> {
    let read = read(&crate_("./apps/tiler"), &crates())?;
    let manifests = ["apps/tiler/Cargo.toml", "crates/geo/Cargo.toml", "crates/other/Cargo.toml", "tools/testkit/Cargo.toml"];
    let expected = closure_of("", ["Cargo.lock", "Cargo.toml", "rust-toolchain.toml"], manifests, ["apps/tiler", "crates/geo", "tools/testkit"], RUST);
    assert_eq!(read, Closure { stubs: BTreeSet::from(["crates/other/src/lib.rs".to_owned()]), ..expected }, "the one member no source of reaches takes a library");
    Ok(())
}

#[test]
fn cargo_closure_equals_what_cargo_metadata_resolves() -> Result<(), Box<dyn Error>> {
    let temporary = TempDir::new()?;
    for (path, text) in CARGO {
        let file = temporary.path().join(path);
        fs_err::create_dir_all(file.parent().ok_or("a fixture path has a folder")?)?;
        fs_err::write(&file, text)?;
        if path.ends_with("/Cargo.toml") {
            fs_err::create_dir_all(file.with_file_name("src"))?;
            fs_err::write(file.with_file_name("src").join("lib.rs"), "")?;
        }
    }
    let metadata = MetadataCommand::new().current_dir(temporary.path()).no_deps().exec()?;
    let relative = |path: &cargo_metadata::camino::Utf8Path| path.strip_prefix(&metadata.workspace_root).map(|path| path.as_str().to_owned());
    let folder = |package: &cargo_metadata::Package| relative(package.manifest_path.parent().unwrap_or(&package.manifest_path));
    let packages = metadata.packages.iter().map(|package| Ok((folder(package)?, package))).collect::<Result<BTreeMap<_, _>, StripPrefixError>>()?;
    let members = metadata.workspace_packages().into_iter().map(folder).collect::<Result<BTreeSet<_>, _>>()?;
    let mut reached = BTreeSet::new();
    let mut next = vec!["apps/tiler".to_owned()];
    while let Some(at) = next.pop() {
        let paths = packages.get(&at).into_iter().flat_map(|package| package.dependencies.iter().filter_map(|dependency| dependency.path.as_deref().map(relative)));
        next.extend(paths.collect::<Result<Vec<_>, _>>()?.into_iter().filter(|path| !reached.contains(path)));
        reached.insert(at);
    }
    let read = read(&crate_("apps/tiler"), &crates())?;
    let folders = read.manifests.iter().map(|manifest| manifest.trim_end_matches("/Cargo.toml").to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(read.sources, reached, "the sources are the path packages cargo reaches from the app");
    assert_eq!(folders, &members | &reached, "the manifests are every member's, a path dependency inside the workspace among them");
    Ok(())
}

#[test]
fn cargo_closure_with_its_stubs_is_a_workspace_cargo_loads() -> Result<(), Box<dyn Error>> {
    // A Cargo workspace whose root is a package, with members declaring targets with and with no `path`, as their sources lay them out.
    const TARGETED: [(&str, &str); 9] = [
        ("Cargo.toml", "[package]\nname = \"site\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\nmembers = [\"apps/*\", \"crates/*\"]\n"),
        ("Cargo.lock", "version = 4\n"),
        ("src/lib.rs", ""),
        ("apps/tiler/Cargo.toml", "[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        ("apps/tiler/src/main.rs", "fn main() {}\n"),
        (
            "crates/tools/Cargo.toml",
            r#"[package]
name = "tools"
version = "0.1.0"
edition = "2024"

[lib]
path = "lib/tools.rs"

[[bin]]
name = "tools"

[[bin]]
name = "probe"
path = "probe.rs"

[[example]]
name = "demo"

[[test]]
name = "it"

[[bench]]
name = "speed"
"#,
        ),
        ("crates/tools/lib/tools.rs", ""),
        ("crates/tools/src/bin/tools.rs", "fn main() {}\n"),
        ("crates/view/Cargo.toml", "[package]\nname = \"view\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\n"),
    ];

    let snapshot = TARGETED.into_iter().map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).collect::<BTreeMap<_, _>>();
    let read = read(&crate_("./apps/tiler"), &snapshot)?;
    let stubs = ["crates/tools/benches/speed.rs", "crates/tools/examples/demo.rs", "crates/tools/src/bin/tools.rs", "crates/tools/tests/it.rs", "crates/view/src/lib.rs", "src/lib.rs"];
    assert_eq!(read.stubs, stubs.into_iter().map(str::to_owned).collect(), "each target with no `path` of a package outside the sources, the root's own among them");
    let temporary = TempDir::new()?;
    let copied = snapshot.iter().filter(|(path, _)| read.files.contains(*path) || read.manifests.contains(*path) || read.sources.iter().any(|source| path.starts_with(&format!("{source}/"))));
    for (path, bytes) in copied.map(|(path, bytes)| (path.as_str(), bytes.as_slice())).chain(read.stubs.iter().map(|stub| (stub.as_str(), &b""[..]))) {
        let file = temporary.path().join(path);
        fs_err::create_dir_all(file.parent().ok_or("a path has a folder")?)?;
        fs_err::write(&file, bytes)?;
    }
    let metadata = MetadataCommand::new().current_dir(temporary.path()).no_deps().other_options(["--offline".to_owned()]).exec();
    assert_matches!(&metadata, Ok(loaded) if loaded.workspace_members.len() == 4, "Cargo loads the closure's paths and stubs alone as the whole workspace");
    Ok(())
}

#[rstest]
#[case::excluded("./crates/legacy", "crates/legacy")]
#[case::no_manifest("./apps/blog", "apps/blog")]
fn cargo_closure_of_a_folder_that_is_no_member_is_refused(#[case] folder: &str, #[case] named: &str) {
    let refused = read(&crate_(folder), &crates());
    assert_matches!(&refused, Err(Read::Closure(ClosureError::Unlisted { folder: unlisted, root })) if unlisted == named && root.is_empty());
}

#[test]
fn cargo_closure_with_no_lockfile_is_refused() {
    let snapshot = crates().into_iter().filter(|(path, _)| path != "Cargo.lock").collect();
    let refused = read(&crate_("./apps/tiler"), &snapshot);
    assert_matches!(&refused, Err(Read::Closure(ClosureError::Unlocked { folder, lockfile: "Cargo.lock" })) if folder == "apps/tiler");
}

/// Each evaluation a reading asked for, by its image, the paths it holds, the folder it runs in, and its command.
type Asked = RefCell<Vec<(&'static str, BTreeSet<String>, String, String)>>;

/// The closure of `base` in `snapshot`, each command answered by `answer` and recorded in `asked`.
fn evaluated(base: &Base, snapshot: &BTreeMap<String, Vec<u8>>, asked: &Asked, answer: impl Fn(&str) -> &'static str) -> Result<Closure, Read> {
    let run = async |evaluation: Evaluation<'_>| {
        let command = evaluation.command.join(" ");
        let printed = answer(&command).as_bytes().to_vec();
        asked.borrow_mut().push((evaluation.image, evaluation.files.keys().map(|path| (*path).to_owned()).collect(), evaluation.workdir, command));
        Ok(printed)
    };
    polled(closure(base, snapshot, run))
}

/// The uv workspace of `live-tests/tests/bases_build_an_app/python`, with an app source and a file below it no reading needs.
fn services() -> BTreeMap<String, Vec<u8>> {
    let files = [
        ("services/pyproject.toml", "[project]\nname = \"studio\"\nversion = \"0.1.0\"\n\n[tool.uv.workspace]\nmembers = [\"apps/*\", \"packages/*\"]\n\n[tool.uv]\npackage = false\n"),
        ("services/.python-version", "3.14\n"),
        ("services/uv.lock", "version = 1\n"),
        ("services/apps/ingest/pyproject.toml", "[project]\nname = \"ingest\"\n"),
        ("services/apps/ingest/src/ingest/__init__.py", "def main(): pass\n"),
        ("services/packages/lib/pyproject.toml", "[project]\nname = \"lib\"\n"),
        ("services/packages/other/pyproject.toml", "[project]\nname = \"other\"\n"),
        ("services/README.md", "Not a manifest\n"),
        ("pyproject.toml", "[project]\nname = \"outside\"\n"),
    ];
    files.into_iter().map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).collect()
}

/// What `uv export --format pylock.toml --only-emit-local` of uv 0.13.10 printed of the app over that workspace, its header left out (a run
/// in the pinned image).
const INGEST: &str = include_str!("../fixtures/bases-uv-ingest.pylock.toml");

#[test]
fn uv_closure_is_what_uv_export_lists_of_the_app_and_of_its_workspace() -> Result<(), Box<dyn Error>> {
    // What it printed of the whole workspace.
    const WORKSPACE: &str = include_str!("../fixtures/bases-uv-workspace.pylock.toml");
    let asked = Asked::default();
    let read = evaluated(&Base::Python(package("./services/apps/ingest")), &services(), &asked, |command| if command.contains("--all-packages") { WORKSPACE } else { INGEST })?;
    let manifests = ["services/apps/ingest/pyproject.toml", "services/packages/lib/pyproject.toml", "services/packages/other/pyproject.toml"];
    let files = ["services/.python-version", "services/pyproject.toml", "services/uv.lock"];
    assert_eq!(read, closure_of("services", files, manifests, ["services/apps/ingest", "services/packages/lib"], UV), "the app's local packages are its sources");
    let held = [files.as_slice(), manifests.as_slice()].concat().into_iter().map(str::to_owned).collect::<BTreeSet<_>>();
    let asked = asked.into_inner().into_iter().map(|(image, paths, workdir, command)| (image, paths == held, workdir, command.contains("--project apps/ingest"))).collect::<Vec<_>>();
    let image = UV.build;
    assert_eq!(
        asked,
        [(image, true, "/repo/services".to_owned(), true), (image, true, "/repo/services".to_owned(), false)],
        "each export runs at the workspace's root over its root files and manifests alone"
    );
    Ok(())
}

#[test]
fn uv_closure_of_a_folder_with_no_pyproject_is_refused() {
    let refused = evaluated(&Base::Python(package("./services/apps/blog")), &services(), &Asked::default(), |_| INGEST);
    assert_matches!(&refused, Err(Read::Closure(ClosureError::Unlisted { folder, root })) if folder == "services/apps/blog" && root == "services");
}

/// The .NET repository of `live-tests/tests/bases_build_an_app/dotnet`, with a `global.json` holding a comment and an import of `Shared`.
fn solution(global: Option<&str>) -> BTreeMap<String, Vec<u8>> {
    let files = [
        ("Directory.Build.props", "<Project />\n"),
        ("apps/api/Api.csproj", "<Project Sdk=\"Microsoft.NET.Sdk\" />\n"),
        ("apps/api/Program.cs", "return;\n"),
        ("libs/Shared/Shared.csproj", "<Project Sdk=\"Microsoft.NET.Sdk\"><Import Project=\"../../build/common.targets\" /></Project>\n"),
        ("libs/Other/Other.csproj", "<Project Sdk=\"Microsoft.NET.Sdk\" />\n"),
        ("build/common.targets", "<Project />\n"),
        ("notes.txt", "Not read\n"),
    ];
    let global = global.map(|text| ("global.json", text));
    iter::chain(files, global).map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).collect()
}

/// The answer of the SDK 11.0.100 to each command of a .NET reading of `Api.csproj` (a run in the pinned image): its restore graph, the
/// projects left as they are and the rest of it out, and the boundaries `-preprocess` marks each file it imports with, one from the SDK and
/// one of the repository among them.
fn sdk(command: &str) -> &'static str {
    const GRAPH: &str = include_str!("../fixtures/bases-dotnet-graph.json");
    const PREPROCESSED: &str = include_str!("../fixtures/bases-dotnet-preprocessed.xml");
    if command.contains("GenerateRestoreGraphFile") { GRAPH } else { PREPROCESSED }
}

#[test]
fn dotnet_closure_is_the_restore_graphs_projects_with_each_file_they_import() -> Result<(), Box<dyn Error>> {
    let asked = Asked::default();
    let global = "{\n  // The SDK band this repository builds with.\n  \"sdk\": { \"version\": \"10.0.400\", \"rollForward\": \"latestFeature\" }\n}\n";
    let read = evaluated(&Base::Dotnet(Dotnet { project: "./apps/api/Api.csproj".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() }), &solution(Some(global)), &asked, sdk)?;
    let sdk10 = Images {
        version: [10, 0, 404],
        build: "mcr.microsoft.com/dotnet/sdk:10.0.404@sha256:8c6edfb26c85153f236d26efebd9ad349aec403583f343f201ee67838b23658d",
        run: "mcr.microsoft.com/dotnet/runtime-deps:10.0.15@sha256:e6702e45635272155c2aa35568bcbdb975595c0afa73e2656a973d0a87703282",
        manager: None,
    };
    let files = ["Directory.Build.props", "build/common.targets", "global.json"];
    assert_eq!(read, closure_of("", files, ["apps/api/Api.csproj", "libs/Shared/Shared.csproj"], ["apps/api", "libs/Shared"], sdk10), "the SDK `global.json` selects reads the projects");
    let held = ["Directory.Build.props", "apps/api/Api.csproj", "build/common.targets", "global.json", "libs/Other/Other.csproj", "libs/Shared/Shared.csproj"].map(str::to_owned);
    let asked = asked.into_inner().into_iter().map(|(image, paths, workdir, _)| (image, paths, workdir)).collect::<Vec<_>>();
    assert_eq!(asked, vec![(sdk10.build, BTreeSet::from(held), "/repo".to_owned()); 2], "both commands run over every file MSBuild, NuGet, and the host read");
    Ok(())
}

#[rstest]
#[case::no_global_json(None, [11, 0, 100])]
#[case::no_version_stated(Some(r#"{ "sdk": {} }"#), [11, 0, 100])]
#[case::patch_by_default_to_the_bands_latest(Some(r#"{ "sdk": { "version": "10.0.400" } }"#), [10, 0, 404])]
#[case::disable_at_a_pinned_version(Some(r#"{ "sdk": { "version": "10.0.404", "rollForward": "disable" } }"#), [10, 0, 404])]
#[case::latest_feature_past_the_band(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "latestFeature" } }"#), [10, 0, 404])]
#[case::major_to_the_next_band_first(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "major" } }"#), [10, 0, 404])]
#[case::major_past_its_major(Some(r#"{ "sdk": { "version": "10.0.500", "rollForward": "major" } }"#), [11, 0, 100])]
#[case::latest_major_to_the_newest(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "latestMajor" } }"#), [11, 0, 100])]
fn dotnet_sdk_is_the_pin_global_json_selects(#[case] global: Option<&str>, #[case] version: [u64; 3]) -> Result<(), Box<dyn Error>> {
    let project = Base::Dotnet(Dotnet { project: "./apps/api/Api.csproj".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() });
    let read = evaluated(&project, &solution(global), &Asked::default(), sdk)?;
    assert_eq!(read.images.version, version, "the catalog pins SDKs 11.0.100 and 10.0.404, chosen under `global.json`'s matching rules");
    Ok(())
}

#[rstest]
#[case::patch_with_no_pin_in_its_band(r#"{ "sdk": { "version": "10.0.100" } }"#, "10.0.100", Roll::Patch)]
#[case::disable_at_a_version_not_pinned(r#"{ "sdk": { "version": "10.0.403", "rollForward": "disable" } }"#, "10.0.403", Roll::Disable)]
#[case::latest_minor_above_every_pin(r#"{ "sdk": { "version": "11.1.100", "rollForward": "latestMinor" } }"#, "11.1.100", Roll::LatestMinor)]
fn dotnet_sdk_no_pin_matches_is_refused_at_its_global_json(#[case] global: &str, #[case] version: &str, #[case] roll: Roll) -> Result<(), SemverError> {
    let project = Base::Dotnet(Dotnet { project: "./apps/api/Api.csproj".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() });
    let refused = evaluated(&project, &solution(Some(global)), &Asked::default(), sdk);
    let stated = Version::parse(version)?;
    assert_matches!(&refused, Err(Read::Closure(ClosureError::Unrolled { path, version: refused, roll: refusing })) if path == "global.json" && *refused == stated && *refusing == roll);
    Ok(())
}

/// A Node, Python, or Rust package folder with nothing of its build stated.
fn package(folder: &str) -> Package { Package { folder: folder.to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() } }

/// The closure of `node('./apps/portfolio')` in the workspace of `DESIGN.md` section 09.1's example.
fn portfolio() -> Closure {
    let manifests = ["apps/portfolio/package.json", "packages/ui/package.json", "packages/unrelated/package.json"];
    closure_of("", ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"], manifests, ["apps/portfolio", "packages/ui"], NODE26)
}

#[test]
fn each_base_generates_its_package_managers_recipe() {
    let sdk = "mcr.microsoft.com/dotnet/sdk:11.0.100@sha256:2794448a07118a6eaf00f29ab5d2bf44928517ce5ff86505a63a69230374f599";
    let dotnet11 =
        Images { version: [11, 0, 100], build: sdk, run: "mcr.microsoft.com/dotnet/runtime-deps:11.0.0@sha256:b392cb6e185b0c02cd8066b8b3b2e78d58f7cc15ba5d52ea3e2bfe8f3c0060f9", manager: None };
    let node = Base::Node(package("./apps/portfolio"));
    let python = Base::Python(package("./services/apps/ingest"));
    let dotnet = Base::Dotnet(Dotnet { project: "./apps/api/Api.csproj".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() });
    let rust = Base::Rust(Crate { folder: "./apps/tiler".to_owned(), bin: Some("tiler".to_owned()), build: None, cache: Vec::new(), env: BTreeMap::new() });
    let ingest = closure_of(
        "services",
        ["services/.python-version", "services/pyproject.toml", "services/uv.lock"],
        ["services/apps/ingest/pyproject.toml", "services/packages/lib/pyproject.toml", "services/packages/other/pyproject.toml"],
        ["services/apps/ingest", "services/packages/lib"],
        UV,
    );
    let api = closure_of("", ["Directory.Build.props"], ["apps/api/Api.csproj", "libs/Shared/Shared.csproj"], ["apps/api", "libs/Shared"], dotnet11);
    let tiler = closure_of("", ["Cargo.lock", "Cargo.toml"], ["apps/tiler/Cargo.toml", "crates/geo/Cargo.toml", "crates/other/Cargo.toml"], ["apps/tiler", "crates/geo"], RUST);
    let tiler = Closure { stubs: BTreeSet::from(["crates/other/src/lib.rs".to_owned()]), ..tiler };
    let cases = [
        (
            Build::Base { base: &node, closure: &portfolio(), file: ("apps/portfolio/zirbana/resources.ts", "export const resources = (): string => \"portfolio\";\n"), served: None },
            include_str!("../fixtures/bases-node.Dockerfile"),
        ),
        (
            Build::Base { base: &python, closure: &ingest, file: ("services/apps/ingest/src/ingest/zirbana/__init__.py", "proof = 1\n"), served: None },
            include_str!("../fixtures/bases-python.Dockerfile"),
        ),
        (
            Build::Base { base: &dotnet, closure: &api, file: ("apps/api/zirbana/Zirbana.g.cs", "namespace Zirbana; public static class Proof { public const int Value = 1; }\n"), served: None },
            include_str!("../fixtures/bases-dotnet.Dockerfile"),
        ),
        (Build::Base { base: &rust, closure: &tiler, file: ("apps/tiler/src/backend/mod.rs", "pub const PROOF: u8 = 7;\n"), served: None }, include_str!("../fixtures/bases-rust.Dockerfile")),
        (Build::Files { folder: "./apps/docs/public" }, include_str!("../fixtures/bases-files.Dockerfile")),
    ];
    for (build, golden) in cases {
        assert_eq!(dockerfile(&build), golden, "{build:?}");
    }
}

#[test]
fn a_pnpm_app_at_its_workspaces_root_prunes_its_development_dependencies_in_place() {
    let solo = closure_of("", ["package.json", "pnpm-lock.yaml"], [], [""], NODE26);
    let build = Build::Base { base: &node("./"), closure: &solo, file: ("zirbana/resources.ts", "export const resources = (): string => \"solo\";\n"), served: None };
    assert_eq!(dockerfile(&build), include_str!("../fixtures/bases-node-root.Dockerfile"), "`pnpm deploy` refuses a package outside a workspace");
}

#[test]
fn files_of_a_base_serve_the_folder_its_build_writes_and_skip_its_packaging() {
    let docs = Base::Node(package("./apps/docs"));
    let read = closure_of("", ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"], ["apps/docs/package.json"], ["apps/docs"], NODE26);
    let build = Build::Base { base: &docs, closure: &read, file: ("apps/docs/zirbana/resources.ts", "export const resources = (): string => \"docs\";\n"), served: Some("dist") };
    assert_eq!(dockerfile(&build), include_str!("../fixtures/bases-files-node.Dockerfile"));
}

#[test]
fn a_stated_build_copies_the_whole_snapshot_runs_its_arguments_under_its_caches_and_reads_each_variable() -> Result<(), Box<dyn Error>> {
    let stated = Package {
        folder: "./apps/portfolio".to_owned(),
        build: Some(nev!["pnpm".to_owned(), "run".to_owned(), "bundle".to_owned()]),
        cache: vec![".cache".to_owned(), "./apps/portfolio/.next/cache".to_owned()],
        env: BTreeMap::from([("ASSET_HOST".to_owned(), Key::try_new("assets")?), ("API_URL".to_owned(), Key::try_new("apiUrl")?)]),
    };
    let node = Base::Node(stated);
    let file = ("apps/portfolio/zirbana/resources.ts", "// A line the delimiter would end:\nZIRBANA\n");
    assert_eq!(dockerfile(&Build::Base { base: &node, closure: &portfolio(), file, served: None }), include_str!("../fixtures/bases-node-stated.Dockerfile"));
    Ok(())
}

/// Tree ids of two paths of an app, the empty tree's and the empty blob's.
fn trees() -> BTreeMap<String, String> {
    BTreeMap::from([("pnpm-lock.yaml".to_owned(), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391".to_owned()), ("apps/portfolio".to_owned(), "4b825dc642cb6eb9a060e54bf8d69288fbee4904".to_owned())])
}

#[test]
fn rebuild_hash_is_the_sha256_of_its_canonical_inputs() -> Result<(), serde_json::Error> {
    let env = BTreeMap::from([("API_URL".to_owned(), "https://api.example".to_owned())]);
    // SHA-256 of `{"dockerfile":"FROM scratch\n","env":{"API_URL":"https://api.example"},"trees":{"apps/portfolio":"4b82…","pnpm-lock.yaml":"e69d…"}}`
    // with each id whole, written by Python's `json.dumps(sort_keys=True, separators=(",", ":"))` and `hashlib.sha256`.
    assert_eq!(rebuild("FROM scratch\n", &env, &trees())?, "0473a9ab3b3660cb1fae7e71acfca630f01cbd760801b997962896802d6f277f");
    Ok(())
}

#[rstest]
#[case::a_tree("FROM scratch\n", "https://api.example", "apps/portfolio", "d564d0bc3dd917926892c55e3706cc116d5b165e")]
#[case::the_dockerfile("FROM scratch AS app\n", "https://api.example", "apps/portfolio", "4b825dc642cb6eb9a060e54bf8d69288fbee4904")]
#[case::a_variable("FROM scratch\n", "https://staging.example", "apps/portfolio", "4b825dc642cb6eb9a060e54bf8d69288fbee4904")]
#[case::a_path("FROM scratch\n", "https://api.example", "apps/blog", "4b825dc642cb6eb9a060e54bf8d69288fbee4904")]
fn rebuild_hash_changes_with_each_input(#[case] dockerfile: &str, #[case] url: &str, #[case] path: &str, #[case] tree: &str) -> Result<(), serde_json::Error> {
    let env = |value: &str| BTreeMap::from([("API_URL".to_owned(), value.to_owned())]);
    let changed = trees().into_iter().filter(|(held, _)| held != "apps/portfolio").chain([(path.to_owned(), tree.to_owned())]).collect();
    assert_ne!(rebuild(dockerfile, &env(url), &changed)?, rebuild("FROM scratch\n", &env("https://api.example"), &trees())?);
    Ok(())
}

#[test]
fn a_stated_rust_build_keeps_the_crates_folder_where_no_binary_is_installed() {
    let stated = Crate {
        folder: "./apps/viewer".to_owned(),
        bin: None,
        build: Some(nev!["trunk".to_owned(), "build".to_owned(), "--release".to_owned()]),
        cache: vec!["apps/viewer/dist".to_owned()],
        env: BTreeMap::new(),
    };
    let rust = Base::Rust(stated);
    let viewer = closure_of("", ["Cargo.lock", "Cargo.toml"], ["apps/viewer/Cargo.toml"], ["apps/viewer"], RUST);
    let build = Build::Base { base: &rust, closure: &viewer, file: ("apps/viewer/src/backend/mod.rs", "pub const PROOF: u8 = 7;\n"), served: None };
    assert_eq!(dockerfile(&build), include_str!("../fixtures/bases-rust-stated.Dockerfile"));
}
