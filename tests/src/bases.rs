//! The bases an app's image is built on (slice S8 of `docs/research/phase-07-plan.md`): the closure of an app in its workspace as its
//! manifests and lockfile state it, the multi-stage Dockerfile the engine generates for each base, and the hash that decides a rebuild, each
//! expected value written from `DESIGN.md` sections 09.1 and 09.2, decisions 344, 350, and 524, and the recipes trials 14 and 28 built and ran.

use core::assert_matches;
use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::path::StripPrefixError;

use cargo_metadata::MetadataCommand;
use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_catalog::{Base, Build, Closure, ClosureError, Crate, Dotnet, Package, cargo, dockerfile, pnpm, rebuild};
use zirbana_types::Key;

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

/// A closure of a workspace at `root` from its parts.
fn closure<const F: usize, const M: usize, const S: usize>(root: &str, files: [&str; F], manifests: [&str; M], sources: [&str; S]) -> Closure {
    let set = |paths: &[&str]| paths.iter().map(|path| (*path).to_owned()).collect();
    Closure { root: root.to_owned(), files: set(&files), manifests: set(&manifests), sources: set(&sources) }
}

#[test]
fn pnpm_closure_follows_workspace_links_through_dev_dependencies_and_leaves_dependents_out() -> Result<(), Box<dyn Error>> {
    let mut snapshot = workspace();
    snapshot.insert("patches/left-pad@1.3.0.patch".to_owned(), b"--- a\n".to_vec());
    snapshot.insert(".npmrc".to_owned(), b"auto-install-peers=true\n".to_vec());
    let read = pnpm("./apps/portfolio", &snapshot)?;
    let manifests = ["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json"];
    let files = [".npmrc", "package.json", "patches", "pnpm-lock.yaml", "pnpm-workspace.yaml"];
    assert_eq!(read, closure("", files, manifests, ["apps/portfolio", "packages/tokens", "packages/ui"]), "pnpm's `{{./apps/portfolio}}...` lists these three");
    Ok(())
}

#[test]
fn pnpm_closure_of_a_workspace_below_the_root_reads_its_own_lockfile() -> Result<(), Box<dyn Error>> {
    let snapshot = workspace().into_iter().map(|(path, bytes)| (format!("web/{path}"), bytes)).collect();
    let read = pnpm("web/packages/ui", &snapshot)?;
    let manifests = ["web/apps/portfolio/package.json", "web/packages/tokens/package.json", "web/packages/ui/package.json", "web/packages/unrelated/package.json"];
    assert_eq!(read, closure("web", ["web/package.json", "web/pnpm-lock.yaml", "web/pnpm-workspace.yaml"], manifests, ["web/packages/tokens", "web/packages/ui"]));
    Ok(())
}

#[rstest]
#[case::no_member("./apps/blog", "apps/blog")]
#[case::the_root("./", "")]
fn pnpm_closure_of_a_folder_no_importer_names_is_refused(#[case] folder: &str, #[case] named: &str) {
    let refused = pnpm(folder, &workspace());
    assert_matches!(&refused, Err(ClosureError::Unlisted { folder: unlisted, root }) if unlisted == named && root.is_empty());
}

#[test]
fn pnpm_closure_with_no_lockfile_at_or_above_the_folder_is_refused() {
    let snapshot = workspace().into_iter().filter(|(path, _)| path != "pnpm-lock.yaml").collect();
    let refused = pnpm("./apps/portfolio", &snapshot);
    assert_matches!(&refused, Err(ClosureError::Unlocked { folder, lockfile: "pnpm-lock.yaml" }) if folder == "apps/portfolio");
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

#[test]
fn cargo_closure_follows_path_dependencies_of_every_kind_and_lists_every_member() -> Result<(), Box<dyn Error>> {
    let read = cargo("./apps/tiler", &crates())?;
    let manifests = ["apps/tiler/Cargo.toml", "crates/geo/Cargo.toml", "crates/other/Cargo.toml", "tools/testkit/Cargo.toml"];
    assert_eq!(read, closure("", ["Cargo.lock", "Cargo.toml", "rust-toolchain.toml"], manifests, ["apps/tiler", "crates/geo", "tools/testkit"]));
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
    let read = cargo("apps/tiler", &crates())?;
    let folders = read.manifests.iter().map(|manifest| manifest.trim_end_matches("/Cargo.toml").to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(read.sources, reached, "the sources are the path packages cargo reaches from the app");
    assert_eq!(folders, &members | &reached, "the manifests are every member's, a path dependency inside the workspace among them");
    Ok(())
}

#[rstest]
#[case::excluded("./crates/legacy", "crates/legacy")]
#[case::no_manifest("./apps/blog", "apps/blog")]
fn cargo_closure_of_a_folder_that_is_no_member_is_refused(#[case] folder: &str, #[case] named: &str) {
    let refused = cargo(folder, &crates());
    assert_matches!(&refused, Err(ClosureError::Unlisted { folder: unlisted, root }) if unlisted == named && root.is_empty());
}

#[test]
fn cargo_closure_with_no_lockfile_is_refused() {
    let snapshot = crates().into_iter().filter(|(path, _)| path != "Cargo.lock").collect();
    let refused = cargo("./apps/tiler", &snapshot);
    assert_matches!(&refused, Err(ClosureError::Unlocked { folder, lockfile: "Cargo.lock" }) if folder == "apps/tiler");
}

/// A Node, Python, or Rust package folder with nothing of its build stated.
fn package(folder: &str) -> Package { Package { folder: folder.to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() } }

/// The closure of `node('./apps/portfolio')` in the workspace of `DESIGN.md` section 09.1's example.
fn portfolio() -> Closure {
    let manifests = ["apps/portfolio/package.json", "packages/ui/package.json", "packages/unrelated/package.json"];
    closure("", ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"], manifests, ["apps/portfolio", "packages/ui"])
}

#[test]
fn each_base_generates_its_package_managers_recipe() -> Result<(), Box<dyn Error>> {
    let node = Base::Node(package("./apps/portfolio"));
    let python = Base::Python(package("./services/apps/ingest"));
    let dotnet = Base::Dotnet(Dotnet { project: "./apps/api/Api.csproj".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() });
    let rust = Base::Rust(Crate { folder: "./apps/tiler".to_owned(), bin: Some("tiler".to_owned()), build: None, cache: Vec::new(), env: BTreeMap::new() });
    let ingest = closure(
        "services",
        ["services/.python-version", "services/pyproject.toml", "services/uv.lock"],
        ["services/apps/ingest/pyproject.toml", "services/packages/lib/pyproject.toml", "services/packages/other/pyproject.toml"],
        ["services/apps/ingest", "services/packages/lib"],
    );
    let api = closure("", ["Directory.Build.props"], ["apps/api/Api.csproj", "libs/Shared/Shared.csproj"], ["apps/api", "libs/Shared"]);
    let tiler = closure("", ["Cargo.lock", "Cargo.toml"], ["apps/tiler/Cargo.toml", "crates/geo/Cargo.toml", "crates/other/Cargo.toml"], ["apps/tiler", "crates/geo"]);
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
        let generated = dockerfile(&build)?;
        assert_eq!(generated, golden, "{build:?}");
    }
    Ok(())
}

#[test]
fn files_of_a_base_serve_the_folder_its_build_writes_and_skip_its_packaging() -> Result<(), Box<dyn Error>> {
    let docs = Base::Node(package("./apps/docs"));
    let closure = closure("", ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"], ["apps/docs/package.json"], ["apps/docs"]);
    let build = Build::Base { base: &docs, closure: &closure, file: ("apps/docs/zirbana/resources.ts", "export const resources = (): string => \"docs\";\n"), served: Some("dist") };
    assert_eq!(dockerfile(&build)?, include_str!("../fixtures/bases-files-node.Dockerfile"));
    Ok(())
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
    assert_eq!(dockerfile(&Build::Base { base: &node, closure: &portfolio(), file, served: None })?, include_str!("../fixtures/bases-node-stated.Dockerfile"));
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
fn a_stated_rust_build_keeps_the_crates_folder_where_no_binary_is_installed() -> Result<(), Box<dyn Error>> {
    let stated = Crate {
        folder: "./apps/viewer".to_owned(),
        bin: None,
        build: Some(nev!["trunk".to_owned(), "build".to_owned(), "--release".to_owned()]),
        cache: vec!["apps/viewer/dist".to_owned()],
        env: BTreeMap::new(),
    };
    let rust = Base::Rust(stated);
    let viewer = closure("", ["Cargo.lock", "Cargo.toml"], ["apps/viewer/Cargo.toml"], ["apps/viewer"]);
    let build = Build::Base { base: &rust, closure: &viewer, file: ("apps/viewer/src/backend/mod.rs", "pub const PROOF: u8 = 7;\n"), served: None };
    assert_eq!(dockerfile(&build)?, include_str!("../fixtures/bases-rust-stated.Dockerfile"));
    Ok(())
}
