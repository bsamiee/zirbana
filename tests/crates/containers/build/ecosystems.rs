use core::assert_matches;
use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use nodejs_semver::Version;
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::ecosystems::PackageManager;
use zirbana_build::ecosystems::discovery::Candidate;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Application, BuildError, BuildInputs, Content, Ecosystem, EcosystemError, VariableName, WorkingTree};

use crate::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const V9: (&str, &str) = (
    "pnpm-lock.yaml",
    "---
lockfileVersion: '9.0'
importers:
  .:
    packageManagerDependencies:
      pnpm: {specifier: 12.23.0, version: 12.23.0}
---
lockfileVersion: '9.0'
importers:
  .: {}
  apps/portfolio:
    dependencies:
      '@studio/ui': {specifier: 'workspace:*', version: 'link:../../packages/ui'}
      bar: {specifier: 'file:../../vendor/bar-1.0.0.tgz', version: 'file:vendor/bar-1.0.0.tgz'}
      foo: {specifier: 'file:../../vendor/foo', version: 'file:vendor/foo'}
      left-pad: {specifier: 1.3.0, version: 1.3.0}
  packages/tokens: {}
  packages/ui:
    devDependencies:
      '@studio/tokens': {specifier: 1.0.0, version: 1.0.0}
  packages/unrelated:
    dependencies:
      '@studio/ui': {specifier: 'workspace:*', version: 'link:../ui'}
packages:
  bar@file:vendor/bar-1.0.0.tgz:
    resolution: {integrity: sha512-AAAA, tarball: 'file:vendor/bar-1.0.0.tgz'}
  foo@file:vendor/foo:
    resolution: {directory: vendor/foo, type: directory}
  left-pad@1.3.0:
    resolution: {integrity: sha512-AAAA}
snapshots:
  foo@file:vendor/foo:
    dependencies:
      '@studio/tokens': link:packages/tokens
  foo@file:vendor/foo(peer@1.0.0):
    dependencies:
      '@studio/unrelated': link:packages/unrelated
",
);

const V13: (&str, &str) = (
    "pnpm-lock.yaml",
    r#"{
	"lockfileVersion": "13.0",
	"settings": {"catalogs": {"default": {"left-pad": "1.3.0"}}},
	"projects": {
		".": {},
		"apps/portfolio": {
			"dependencies": {"@studio/unrelated": {"specifier": "workspace:*", "injected": true}, "left-pad": "catalog:"},
			"optionalDependencies": {"ui": "workspace:@studio/ui@*"},
		},
		"packages/tokens": {"name": "@studio/tokens"},
		"packages/ui": {"name": "@studio/ui", "devDependencies": {"@studio/tokens": "workspace:^"}},
		"packages/unrelated": {},
	},
	"packages": {
		"@studio/unrelated@file:packages/unrelated": {},
		"bar@file:vendor/bar-1.0.0.tgz": {"resolution": {"tarball": "file:vendor/bar-1.0.0.tgz"}, "integrity": "sha512-AAAA"},
		"foo@file:vendor/foo": {},
		"left-pad@1.3.0": {"integrity": "sha512-AAAA"},
	},
}
"#,
);

#[derive(Debug, thiserror::Error)]
enum Read {
    #[error(transparent)]
    Ecosystem(#[from] EcosystemError),
    #[error("the reading asks {0}")]
    Asked(String),
}

async fn read(ecosystem: Ecosystem, files: &BTreeMap<String, Vec<u8>>) -> Result<BuildInputs, Read> {
    Application { project: String::new(), ecosystem, .. }.inputs(files, async |evaluation: Evaluation<'_>| Err(Read::Asked(evaluation.image.reference.clone()))).await
}

async fn node(folder: &str, lock: (&str, &str), changed: &[(&str, &str)]) -> Result<BuildInputs, Read> {
    let held = [
        lock,
        ("package.json", r#"{ "packageManager": "pnpm@12.23.0" }"#),
        ("apps/portfolio/package.json", r#"{ "name": "portfolio" }"#),
        ("packages/tokens/package.json", r#"{ "name": "@studio/tokens" }"#),
        ("packages/ui/package.json", r#"{ "name": "@studio/ui", "devDependencies": { "@studio/tokens": "1.0.0" } }"#),
        ("packages/unrelated/package.json", r#"{ "name": "@studio/unrelated", "dependencies": { "@studio/ui": "1.0.0" } }"#),
        ("vendor/foo/package.json", r#"{ "name": "foo" }"#),
        ("patches/left-pad.patch", ""),
        ("pnpm-workspace.yaml", ""),
        ("tsconfig.base.json", ""),
        (".npmrc", ""),
    ];
    let files = held.iter().chain(changed).map(|(path, text)| (format!("web/{path}"), text.as_bytes().to_vec())).collect();
    read(Ecosystem::Node { folder: folder.into(), .. }, &files).await
}

async fn wrote(folder: &Path, path: &str, bytes: &[u8]) -> io::Result<()> {
    let file = folder.join(path);
    fs_err::tokio::create_dir_all(file.parent().unwrap_or(folder)).await?;
    fs_err::tokio::write(file, bytes).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn an_explicit_relative_manifest_selects_the_app_beside_a_dockerfile(#[values("pyproject.toml", "requirements.txt")] selected: &str) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let manifest = b"[project]\nname = 'web'\n[project.scripts]\nserve = 'web:main'\n[build-system]\nrequires = ['setuptools']";
    wrote(home.path(), "api/pyproject.toml", manifest).await?;
    wrote(home.path(), "api/requirements.txt", b"").await?;
    wrote(home.path(), "api/Dockerfile", b"FROM scratch").await?;
    let path = Path::new("api").join(selected);
    let found = WorkingTree::read(home.path()).await?.discover(Some(&Path::new(".").join(&path))).await?;
    let candidates = found.into_iter().map(|(file, candidate)| candidate.map(|app| (file, app))).collect::<Result<Vec<_>, _>>()?;
    let app = Application { project: "web".to_owned(), ecosystem: Ecosystem::Python { folder: "api".into() }, .. };
    let want = Candidate { content: Content::Application(app), entry: Some(nev!["serve".to_owned()]) };
    assert_eq!(candidates, [(path, want)], "explicit {selected}");
    Ok(())
}

#[tokio::test]
async fn the_workspace_app_keeps_its_sources_and_dependencies_without_its_siblings() -> Result<(), Read> {
    let root = r#"{"packageManager":"pnpm@12.23.0","dependencies":{"@studio/ui":"workspace:*"}}"#;
    let files = [("package.json", root), ("server.js", ""), ("packages/ui/index.ts", ""), ("packages/unrelated/index.ts", "")];
    let inputs = node("web", V9, &files).await?;
    let held = files.map(|(name, _)| Path::new("web").join(name));
    let asset = Path::new(std::ffi::OsStr::from_bytes(b"web/media-\xff"));
    let sources = inputs.source_paths(held.iter().map(PathBuf::as_path).chain([asset]));
    let included = |path: &Path| sources.iter().any(|source| path.starts_with(source));
    assert!(included(Path::new("web/server.js")) && included(Path::new("web/packages/ui/index.ts")) && included(asset));
    assert!(!included(Path::new("web/packages/unrelated/index.ts")));
    Ok(())
}

#[tokio::test]
async fn a_members_install_does_not_capture_private_copies_of_workspace_configuration() -> Result<(), Read> {
    let app = "web/apps/portfolio";
    let regular = node(app, V9, &[]).await?;
    let private = node(app, V9, &[(".npmrc.local", "personal login"), ("package.json.orig", "previous manifest")]).await?;
    assert_eq!(private, regular);
    Ok(())
}

#[rstest]
#[case::alias("pnpm@12.23.0", "npm:ui@1.0.0", ("pnpm-lock.yaml", "importers: {.: {}, apps/portfolio: {dependencies: {'@studio/ui': 'ui@1.0.0'}}, packages/ui: {name: '@studio/ui'}}"))]
#[case::pnpm("pnpm@12.23.0", "1.0.0", ("pnpm-lock.yaml", "importers: {.: {}, apps/portfolio: {dependencies: {'@studio/ui': '1.0.0'}}, packages/ui: {name: '@studio/ui'}}"))]
#[case::npm(
    "npm@12.2.3",
    "1.0.0",
    ("package-lock.json", r#"{"packages":{"":{},"apps/portfolio":{},"packages/ui":{},
        "node_modules/@studio/ui":{"link":true,"resolved":"packages/ui"},
        "apps/portfolio/node_modules/@studio/ui":{"version":"1.0.0"}}}"#)
)]
#[case::bun(
    "bun@1.5.0",
    "1.0.0",
    ("bun.lock", r#"{"workspaces":{"":{},"apps/portfolio":{"name":"portfolio"},"packages/ui":{"name":"@studio/ui"}},
        "packages":{"@studio/ui":["@studio/ui@workspace:packages/ui"],"portfolio/@studio/ui":["@studio/ui@1.0.0","",{}]}}"#)
)]
#[case::yarn(
    "yarn@4.19.0",
    "1.0.0",
    ("yarn.lock", r#"
"studio@workspace:.":
  resolution: "studio@workspace:."
"portfolio@workspace:apps/portfolio":
  resolution: "portfolio@workspace:apps/portfolio"
"@studio/ui@workspace:packages/ui":
  resolution: "@studio/ui@workspace:packages/ui"
"@studio/ui@npm:1.0.0":
  resolution: "@studio/ui@npm:1.0.0"
"#)
)]
#[tokio::test]
async fn a_registry_resolution_does_not_read_the_workspace_package_it_shadows(#[case] manager: &str, #[case] specifier: &str, #[case] lock: (&str, &str)) -> Result<(), Read> {
    let root = format!(r#"{{"packageManager":"{manager}"}}"#);
    let app = format!(r#"{{"name":"portfolio","dependencies":{{"@studio/ui":"{specifier}"}}}}"#);
    let inputs = node("web/apps/portfolio", lock, &[("package.json", &root), ("apps/portfolio/package.json", &app), ("packages/ui/package.json", "")]).await?;
    assert_eq!(inputs.sources, BTreeSet::from(["web/apps/portfolio".to_owned()]));
    Ok(())
}

#[tokio::test]
async fn a_relative_workspace_dependency_requires_its_transitive_manifest() {
    let lock = ("package-lock.json", include_str!("fixtures/node/package-lock.json"));
    let app = r#"{"name":"portfolio","dependencies":{"@studio/ui":"../../packages/ui"}}"#;
    let missing = "packages/tokens/package.json";
    let inputs = node("web/apps/portfolio", lock, &[("apps/portfolio/package.json", app), (missing, "")]).await;
    assert_matches!(inputs, Err(Read::Ecosystem(EcosystemError::Malformed { input, .. })) if Path::new(&input) == Path::new("web").join(missing));
}

#[tokio::test]
async fn a_uv_member_only_needs_local_wheels_in_its_dependency_graph() -> Result<(), Read> {
    let lock = r#"
[[package]]
name = "api"
source = { virtual = "apps/api" }
dependencies = [{ name = "client", version = "1.0", source = { path = "vendor/client.whl" } }]

[[package]]
name = "client"
version = "1.0"
source = { path = "vendor/client.whl" }

[[package]]
name = "tools"
source = { virtual = "apps/tools" }
dependencies = [{ name = "client", version = "2.0", source = { path = "../external/other.whl" } }]

[[package]]
name = "client"
version = "2.0"
source = { path = "../external/other.whl" }
"#;
    let files = BTreeMap::from([("uv.lock".to_owned(), lock.as_bytes().to_vec())]);
    let inputs = read(Ecosystem::Python { folder: "apps/api".into() }, &files).await?;
    assert_eq!(inputs.sources, BTreeSet::from(["apps/api", "vendor/client.whl"].map(str::to_owned)));
    assert_matches!(read(Ecosystem::Python { folder: "apps/tools".into() }, &files).await, Err(Read::Ecosystem(EcosystemError::Outside { path })) if path == Path::new("../external/other.whl"));
    Ok(())
}

#[rstest]
#[case::pnpm_9(
    "pnpm@12.23.0",
    V9,
    r#""dependencies": { "@studio/ui": "workspace:*", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#,
    &["vendor/foo"],
    &[],
    &[]
)]
#[case::pnpm_13_with_an_injected_member_and_another_name(
    "pnpm@12.23.0",
    V13,
    r#""dependencies": { "@studio/unrelated": "workspace:*", "bar": "file:../../vendor/bar-1.0.0.tgz" }, "optionalDependencies": { "design": "workspace:@studio/ui@*" }"#,
    &[],
    &[],
    &["packages/unrelated"]
)]
#[case::npm(
    "npm@12.2.3",
    ("package-lock.json", include_str!("fixtures/node/package-lock.json")),
    r#""dependencies": { "@studio/ui": "../../packages/ui", "bar": "../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#,
    &[],
    &["vendor/foo/package.json"],
    &["vendor/foo"]
)]
#[case::yarn(
    "yarn@4.19.0",
    ("yarn.lock", include_str!("fixtures/node/yarn.lock")),
    r#""dependencies": { "@studio/ui": "npm:1.0.0", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "portal:../../vendor/foo", "left-pad": "patch:left-pad@npm%3A1.3.0#~/patches/left-pad.patch" }"#,
    &["vendor/foo"],
    &[],
    &["vendor/foo"]
)]
#[case::bun(
    "bun@1.5.0",
    ("bun.lock", include_str!("fixtures/node/bun.lock")),
    r#""dependencies": { "@studio/ui": "1.0.0", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#,
    &["vendor/foo"],
    &[],
    &[]
)]
#[tokio::test]
async fn a_node_app_is_built_from_the_files_its_install_reads_and_the_source_it_reaches(
    #[case] manager: &str,
    #[case] lock: (&str, &str),
    #[case] dependencies: &str,
    #[case] files: &[&str],
    #[case] manifests: &[&str],
    #[case] sources: &[&str],
) -> Result<(), Read> {
    let (root, app) = (format!(r#"{{ "packageManager": "{manager}" }}"#), format!(r#"{{ "name": "portfolio", {dependencies} }}"#));
    let read = node("./web/apps/portfolio", lock, &[("package.json", &root), ("apps/portfolio/package.json", &app)]).await?;
    let web = |shared: &[&str], own: &[&str]| shared.iter().chain(own).map(|path| format!("web/{path}")).collect::<BTreeSet<_>>();
    let want = [
        web(&[".npmrc", "package.json", "patches/left-pad.patch", "pnpm-workspace.yaml", "tsconfig.base.json", "vendor/bar-1.0.0.tgz", lock.0], files),
        web(&["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json"], manifests),
        web(&["apps/portfolio", "packages/tokens", "packages/ui"], sources),
    ];
    assert_eq!((read.root.as_str(), [read.files, read.manifests, read.sources]), ("web", want), "root, files before the install, manifests of the members, and linked sources");
    Ok(())
}

#[tokio::test]
async fn a_crate_is_built_from_what_cargo_links_and_its_files_load_alone_with_every_member() -> Result<(), Box<dyn Error>> {
    let package = |name: &str, rest: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{rest}");
    let fixture = [
        (".cargo/config.toml", "[build]\ntarget-dir = \"out\"\n".to_owned()),
        ("Cargo.toml", package("site", "[workspace]\nmembers = [\"apps/*\", \"crates/*\"]\n[workspace.dependencies]\ngeo = { path = \"crates/geo\" }\n")),
        ("src/lib.rs", String::new()),
        ("apps/tiler/Cargo.toml", package("tiler", "[dependencies]\ngeo.workspace = true\n[dev-dependencies]\ncodes = { path = \"../../tools/codes\" }\n")),
        ("apps/tiler/src/main.rs", String::new()),
        (
            "crates/geo/Cargo.toml",
            package("geo", "[target.'cfg(unix)'.dev-dependencies]\ntestkit = { path = \"../../tools/testkit\" }\n[build-dependencies]\ncodes = { path = \"../../tools/codes\" }\n"),
        ),
        ("crates/geo/src/lib.rs", String::new()),
        ("crates/other/Cargo.toml", package("other", "[lib]\npath = \"lib/other.rs\"\n[dependencies]\ngeo.workspace = true\n")),
        ("crates/other/lib/other.rs", String::new()),
        ("crates/other/asset.txt", String::new()),
        ("crates/other/src/bin/probe.rs", String::new()),
        ("crates/other/tests/it.rs", String::new()),
        ("tools/codes/Cargo.toml", package("codes", "")),
        ("tools/codes/src/lib.rs", String::new()),
        ("tools/testkit/Cargo.toml", package("testkit", "")),
        ("tools/testkit/src/lib.rs", String::new()),
    ];
    let home = TempDir::new()?;
    let [whole, asked, part] = ["whole", "asked", "part"].map(|name| home.path().join(name));
    for (path, text) in &fixture {
        wrote(&whole, path, text.as_bytes()).await?;
    }
    let resolved = async |folder: &Path, options: &[&str]| {
        let printed = shell(folder, r#"cargo metadata --format-version 1 "$@""#, options).await?;
        Ok::<_, io::Error>(printed.replace(&folder.display().to_string(), "/repo"))
    };
    let want = resolved(&whole, &[]).await?;
    let working = WorkingTree::read(&whole).await?;
    let held = working.manifests().await?;
    let run = async |Evaluation { files, command, .. }: Evaluation<'_>| {
        for (path, bytes) in files {
            wrote(&asked, path, bytes).await?;
        }
        let printed = shell(&asked, r#"exec "$@""#, &command.iter().map(String::as_str).collect::<Vec<_>>()).await?;
        Ok::<_, BuildError>(printed.replace(&asked.display().to_string(), "/repo").into_bytes())
    };
    let ecosystem = Ecosystem::Rust { folder: "./apps/tiler".into(), binary: None };
    let read = Application { project: String::new(), ecosystem, .. }.inputs(held, &run).await?;
    assert_eq!(read.sources, ["apps/tiler", "crates/geo", "tools/codes"].map(str::to_owned).into(), "through workspace and build tables, without what tests alone use");
    let is_kept = |path: &String| [&read.files, &read.manifests, &read.placeholders].iter().any(|kept| kept.contains(path)) || read.sources.iter().any(|source| Path::new(path).starts_with(source));
    for (path, bytes) in held.iter().filter(|(path, _)| is_kept(path)) {
        wrote(&part, path, bytes).await?;
    }
    assert_eq!(resolved(&part, &["--locked"]).await?, want, "the reduced tree keeps its configuration, each member and its targets under the same lockfile");
    let root = Application { project: String::new(), ecosystem: Ecosystem::Rust { folder: ".".into(), binary: None }, .. }.inputs(held, run).await?;
    let sources = root.source_paths(working.paths());
    let included = |path: &str| sources.iter().any(|source| Path::new(path).starts_with(source));
    assert!(included("src/lib.rs") && !included("crates/other/asset.txt"), "the root crate excludes a nested member it does not build");
    Ok(())
}

#[rstest]
#[case::folder_no_importer_names(
    "web/apps/blog",
    &[],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unlisted { folder, root } if folder == Path::new("web/apps/blog") && root == Path::new("web"))
)]
#[case::no_lockfile_at_or_above(
    "apps/portfolio",
    &[],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unlocked { folder, .. } if folder == Path::new("apps/portfolio"))
)]
#[case::lockfiles_of_two_package_managers(
    "web/apps/portfolio",
    &[("yarn.lock", "")],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Contested { folder, lockfiles } if folder == Path::new("web") && *lockfiles == ["pnpm-lock.yaml", "yarn.lock"])
)]
#[case::node_range_no_pin_admits(
    "web/apps/portfolio",
    &[("apps/portfolio/package.json", r#"{ "engines": { "node": ">=1000" } }"#)],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unsatisfied { path, offered, .. } if path == Path::new("web/apps/portfolio/package.json") && !offered.is_empty())
)]
#[case::package_manager_with_no_exact_version(
    "web/apps/portfolio",
    &[("package.json", r#"{ "packageManager": "pnpm@^12" }"#)],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { path, manager: PackageManager::Pnpm, field: "packageManager" } if path == Path::new("web/package.json"))
)]
#[case::dev_engines_name_another_manager(
    "web/apps/portfolio",
    &[("package.json", r#"{ "packageManager": "pnpm@12.23.0", "devEngines": { "packageManager": { "name": "npm", "version": "^11" } } }"#)],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { path, manager: PackageManager::Pnpm, field: "devEngines.packageManager" } if path == Path::new("web/package.json"))
)]
#[case::dev_engines_range_the_lockfile_records_no_version_of(
    "web/apps/portfolio",
    &[("package.json", r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "^13" } } }"#)],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { path, manager: PackageManager::Pnpm, field: "devEngines.packageManager" } if path == Path::new("web/package.json"))
)]
#[tokio::test]
async fn a_node_app_no_build_can_install_is_refused_naming_its_cause(#[case] app: &str, #[case] changed: &[(&str, &str)], #[case] is_cause: fn(&EcosystemError) -> bool) {
    let read = node(app, V9, changed).await;
    assert_matches!(&read, Err(Read::Ecosystem(refused)) if is_cause(refused));
}

#[rstest]
#[case::the_apps_node_and_the_workspaces_pnpm(
    r#"{ "packageManager": "pnpm@11.4.2+sha512.0f0f", "engines": { "node": ">=26" } }"#,
    r#"{ "packageManager": "yarn@4.5.0", "engines": { "node": "^22 || ^24" } }"#,
    (11, 4, 2)
)]
#[case::dev_engines_first_at_the_version_the_lockfile_records(
    r#"{ "packageManager": "pnpm@11.4.2", "engines": { "node": "^22 || ^24" },
        "devEngines": { "packageManager": [{ "name": "npm", "version": "^11" }, { "name": "pnpm", "version": "^12.20.0" }] } }"#,
    "{}",
    (12, 23, 0)
)]
#[case::an_exact_version_the_lockfile_does_not_record(
    r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "12.24.0" }, "runtime": { "name": "node", "version": "^22 || ^24" } } }"#,
    "{}",
    (12, 24, 0)
)]
#[tokio::test]
async fn node_is_the_newest_pin_in_range_and_pnpm_the_release_it_switches_to_itself(#[case] root: &str, #[case] app: &str, #[case] pnpm: (u64, u64, u64)) -> Result<(), Box<dyn Error>> {
    let read = node("web/apps/portfolio", V9, &[("package.json", root), ("apps/portfolio/package.json", app)]).await?;
    let image: Reference = read.images.builder.reference.parse()?;
    assert_eq!((image.tag().and_then(|tag| tag.split('.').next()), read.package_manager), (Some("24"), Some(Version::from(pnpm))), "{root}\n{app}");
    Ok(())
}

#[rstest]
#[case::no_version("", Some([11, 0, 1]))]
#[case::patch_by_default_within_its_band(r#""version": "10.0.400""#, Some([10, 0, 4]))]
#[case::patch_by_default_past_its_band(r#""version": "10.0.100""#, None)]
#[case::disable_at_a_version_no_pin_holds(r#""version": "10.0.403", "rollForward": "disable""#, None)]
#[case::latest_feature_past_its_band(r#""version": "10.0.100", "rollForward": "latestFeature""#, Some([10, 0, 4]))]
#[case::minor_never_past_its_major(r#""version": "10.0.500", "rollForward": "minor""#, None)]
#[case::major_to_the_nearest_band_first(r#""version": "10.0.100", "rollForward": "major""#, Some([10, 0, 4]))]
#[case::major_past_its_major(r#""version": "10.0.500", "rollForward": "major""#, Some([11, 0, 1]))]
#[tokio::test]
async fn dotnet_sdk_is_the_pinned_band_global_json_rolls_forward_to(#[case] sdk: &str, #[case] band: Option<[u64; 3]>) -> Result<(), Box<dyn Error>> {
    let global = format!(r#"{{ "sdk": {{ {sdk} }} }} // .NET reads comments here"#);
    let files = BTreeMap::from([("Api.csproj".to_owned(), Vec::new()), ("global.json".to_owned(), global.into_bytes())]);
    let found = match read(Ecosystem::Dotnet { project: "Api.csproj".into() }, &files).await {
        Err(Read::Asked(image)) => {
            let image: Reference = image.parse()?;
            let version = semver::Version::parse(image.tag().ok_or("the SDK image's version")?)?;
            Some([version.major, version.minor, version.patch / 100])
        }
        Err(Read::Ecosystem(EcosystemError::Unrolled { .. })) => None,
        other => return Err(format!("{other:?}").into()),
    };
    assert_eq!(found, band, "the catalog pins the bands 10.0.4xx and 11.0.1xx");
    Ok(())
}

#[rstest]
#[case::words("MY VAR")]
#[case::nothing("")]
#[case::digit_first("1A")]
#[case::another_instruction("A\nRUN")]
#[case::platform_buildkit_sets("TARGETARCH")]
fn a_name_no_variable_of_a_build_can_have_is_refused(#[case] name: &str) {
    assert_matches!(name.parse::<VariableName>(), Err(EcosystemError::Variable { name: refused }) if refused == name);
}

#[rstest]
#[case::none(&["package.json"], Ok(None))]
#[case::one(&["package.json", "bun.lock"], Ok(Some(PackageManager::Bun)))]
#[case::two(&["package-lock.json", "pnpm-lock.yaml"], Err(["pnpm-lock.yaml", "package-lock.json"]))]
fn a_folder_names_one_package_manager_or_every_lockfile_in_the_way(#[case] files: &[&str], #[case] want: Result<Option<PackageManager>, [&str; 2]>) -> io::Result<()> {
    let folder = TempDir::new()?;
    files.iter().try_for_each(|file| fs_err::write(folder.path().join(file), ""))?;
    let found = PackageManager::of(folder.path()).map_err(|refused| if let EcosystemError::Contested { lockfiles, .. } = refused { lockfiles } else { Vec::new() });
    assert_eq!(found, want.map_err(Vec::from));
    Ok(())
}
