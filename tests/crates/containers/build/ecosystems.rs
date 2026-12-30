use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use nodejs_semver::Version;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, Os};
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::ecosystems::PackageManager;
use zirbana_build::{
    Application, BaseImages, BuildError, Candidate, Content, Dockerfile, Ecosystem, EcosystemError, Evaluation, Inputs, Purpose, Reaction, Recipe, VariableError, VariableName, WorkingTree,
};
use zirbana_filesystem::existing;
use zirbana_registry::{PinnedImage, platforms};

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
  .:
    dependencies:
      '@studio/ui': {specifier: 'workspace:*', version: 'link:packages/ui'}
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
  pad@file:vendor/pad-1.0.0.tgz:
    resolution: {integrity: sha512-AAAA, tarball: 'file:vendor/pad-1.0.0.tgz'}
snapshots:
  foo@file:vendor/foo:
    dependencies:
      '@studio/tokens': link:packages/tokens
  foo@file:vendor/foo(peer@1.0.0):
    dependencies:
      '@studio/unrelated': link:packages/unrelated
  left-pad@1.3.0:
    dependencies:
      pad: file:vendor/pad-1.0.0.tgz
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
			"dependencies": {
				"@studio/unrelated": {"specifier": "workspace:*", "injected": true},
				"bar": {"specifier": "file:../../vendor/bar-1.0.0.tgz", "version": "file:vendor/bar-1.0.0.tgz"},
				"foo": {"specifier": "file:../../vendor/foo", "version": "file:vendor/foo"},
				"left-pad": "catalog:",
			},
			"optionalDependencies": {"ui": "workspace:@studio/ui@*"},
		},
		"packages/tokens": {},
		"packages/ui": {"name": "@studio/ui", "devDependencies": {"@studio/tokens": "1.0.0"}},
		"packages/unrelated": {"dependencies": {"@studio/ui": "workspace:*"}},
	},
	"packages": {
		"@studio/tokens@1.0.0": {"integrity": "sha512-AAAA"},
		"@studio/unrelated@file:packages/unrelated": {"dependencies": {"@studio/ui": {"specifier": "workspace:*", "version": "link:packages/ui"}}},
		"bar@file:vendor/bar-1.0.0.tgz": {"resolution": {"tarball": "file:vendor/bar-1.0.0.tgz"}, "integrity": "sha512-AAAA"},
		"foo@file:vendor/foo": {"dependencies": {"@studio/tokens": {"specifier": "workspace:*", "version": "link:packages/tokens"}}},
		"left-pad@1.3.0": {"integrity": "sha512-AAAA", "dependencies": {"pad": "file:vendor/pad-1.0.0.tgz"}},
		"pad@file:vendor/pad-1.0.0.tgz": {"resolution": {"tarball": "file:vendor/pad-1.0.0.tgz"}, "integrity": "sha512-AAAA"},
	},
}
"#,
);

const PINS: &str = r#"{ "devEngines": { "packageManager": [{ "name": "bun", "version": "1.5.0" }, { "name": "pnpm", "version": "12.23.0" }, { "name": "yarn", "version": "4.19.0" }] } }"#;

const LOCK: &str = "version = 4

[[package]]
name = \"tiler\"
version = \"0.1.0\"
";

#[derive(Debug, thiserror::Error)]
enum Read {
    #[error(transparent)]
    Ecosystem(#[from] EcosystemError),
    #[error("the reading asks {image}")]
    Asked { image: String, key: Digest },
}

fn tree(files: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> { files.iter().map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec())).collect() }

async fn read(ecosystem: Ecosystem, files: &BTreeMap<String, Vec<u8>>) -> Result<Recipe, Read> {
    let platform = platforms::new(Os::Linux, Arch::Amd64, None);
    let asked = async |evaluation: Evaluation<'_>| Err(Read::Asked { image: evaluation.image.reference.whole(), key: evaluation.key(&platform) });
    Application { project: String::new(), ecosystem, .. }.recipe(Purpose::Release, files, asked).await
}

fn workspace(lock: (&str, &str), changed: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
    let files = [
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
    files.iter().chain(changed).map(|(path, text)| (format!("web/{path}"), text.as_bytes().to_vec())).collect()
}

fn local(recipe: &Recipe) -> Vec<&str> {
    let folders = |path: &&String| ["web/apps/", "web/packages/", "web/vendor/"].iter().any(|folder| path.starts_with(folder));
    recipe.build.inputs.paths.iter().chain(&recipe.dependencies.inputs.paths).filter(folders).filter_map(|path| path.strip_prefix("web/")).collect()
}

async fn node(folder: &str, lock: (&str, &str), changed: &[(&str, &str)]) -> Result<Recipe, Read> { read(Ecosystem::Node { folder: folder.into(), .. }, &workspace(lock, changed)).await }

fn requested(version: &semver::Version, patches: i64, roll: &str) -> String {
    let patch = version.patch.saturating_add_signed(patches);
    format!(r#""version": "{}.{}.{patch}", "rollForward": "{roll}""#, version.major, version.minor)
}

fn dotnet(sdk: &str) -> BTreeMap<String, Vec<u8>> { tree(&[("Api.csproj", ""), ("global.json", &format!(r#"{{ "sdk": {{ {sdk} }} }} // .NET reads comments here"#))]) }

async fn offered() -> Result<[semver::Version; 2], Box<dyn Error>> {
    match read(Ecosystem::Dotnet { project: "Api.csproj".into() }, &dotnet(r#""version": "1.0.100", "rollForward": "disable""#)).await {
        Err(Read::Ecosystem(EcosystemError::Unrolled { offered, .. })) => match offered.as_slice() {
            [oldest, .., newest] => Ok([oldest.clone(), newest.clone()]),
            offered => Err(format!("{} SDKs", offered.len()).into()),
        },
        other => Err(format!("{other:?}").into()),
    }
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
    let found = WorkingTree::read(home.path(), None).await?.discover(Some(&Path::new(".").join(&path))).await?;
    let candidates = found.into_iter().map(|(file, candidate)| candidate.map(|app| (file, app))).collect::<Result<Vec<_>, _>>()?;
    let app = Application { project: "web".to_owned(), ecosystem: Ecosystem::Python { folder: "api".into() }, .. };
    let want = Candidate { content: Content::Application(app), entry: Some(nev!["serve".to_owned()]) };
    assert_eq!(candidates, [(path, want)], "explicit {selected}");
    Ok(())
}

#[tokio::test]
async fn a_folder_offers_each_app_once_and_names_the_manifest_it_cannot_read() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let files = [
        ("api/Dockerfile", "FROM scratch"),
        ("api/pyproject.toml", "[project]\nname = 'api'\n[project.scripts]\napi = 'api:main'"),
        ("api/requirements.txt", ""),
        ("broken/package.json", "{"),
        ("docs/index.html", ""),
        ("jobs/pyproject.toml", "[project]\nname = 'jobs'\n[project.scripts]\nwork = 'jobs:main'\n[build-system]\nrequires = ['setuptools']"),
        ("jobs/requirements.txt", ""),
        ("tiler/Cargo.lock", LOCK),
        ("tiler/Cargo.toml", "[package]\nname = 'tiler'\nversion = '0.1.0'\ndefault-run = 'tiles'"),
        ("tiler/src/bin/tiles.rs", ""),
        ("tiler/src/main.rs", ""),
        ("web/node_modules/tool/package.json", r#"{"name":"tool","scripts":{"start":"node ."}}"#),
        ("web/package.json", r#"{"name":"web","packageManager":"pnpm@12.23.0","scripts":{"start":"node ."}}"#),
        ("web/pnpm-lock.yaml", "{lockfileVersion: '9.0', importers: {.: {}}}"),
    ];
    for (path, text) in files {
        wrote(home.path(), path, text.as_bytes()).await?;
    }
    let found = WorkingTree::read(home.path(), None).await?.discover(None).await?;
    let found = found.into_iter().map(|(path, candidate)| (path, candidate.map_err(|refused| if let EcosystemError::Malformed { input, .. } = refused { input } else { refused.to_string() })));
    let app = |project: &str, ecosystem, entry| Candidate { content: Content::Application(Application { project: project.to_owned(), ecosystem, .. }), entry };
    let want = [
        ("api/Dockerfile", Ok(Candidate { content: Content::Dockerfile(Dockerfile { path: "api/Dockerfile".into(), .. }), entry: None })),
        ("broken/package.json", Err("broken/package.json".to_owned())),
        ("jobs/pyproject.toml", Ok(app("jobs", Ecosystem::Python { folder: "jobs".into() }, Some(nev!["work".to_owned()])))),
        ("tiler/Cargo.toml", Ok(app("tiler", Ecosystem::Rust { folder: "tiler".into(), binary: Some("tiles".to_owned()) }, None))),
        ("web/package.json", Ok(app("web", Ecosystem::Node { folder: "web".into(), .. }, None))),
    ];
    assert_eq!(found.collect::<BTreeMap<_, _>>(), want.map(|(path, candidate)| (PathBuf::from(path), candidate)).into());
    Ok(())
}

#[tokio::test]
async fn the_workspace_app_keeps_its_sources_and_dependencies_without_its_siblings() -> Result<(), Read> {
    let root = r#"{"packageManager":"pnpm@12.23.0","dependencies":{"@studio/ui":"workspace:*"}}"#;
    let files = [("package.json", root), ("server.js", ""), ("packages/ui/index.ts", ""), ("packages/unrelated/index.ts", "")];
    let recipe = node("web", V9, &files).await?;
    let held = files.map(|(name, _)| Path::new("web").join(name));
    let asset = Path::new(std::ffi::OsStr::from_bytes(b"web/media-\xff"));
    let sources = recipe.build.inputs.select(held.iter().map(PathBuf::as_path).chain([asset]));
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
#[case::without_the_tools_of_the_root(false, &["web/packages/tokens"])]
#[case::with_them(true, &["web/packages/tokens", "web/packages/ui"])]
#[tokio::test]
async fn a_member_of_a_pnpm_workspace_gets_the_local_packages_of_its_root_on_request(#[case] include_workspace_root: bool, #[case] want: &[&str]) -> Result<(), Read> {
    let recipe = read(Ecosystem::Node { folder: "web/packages/tokens".into(), include_workspace_root }, &workspace(V9, &[])).await?;
    let sources = recipe.build.inputs.paths.iter().map(String::as_str).filter(|path| path.starts_with("web/packages/")).collect::<Vec<_>>();
    assert_eq!(sources, want);
    Ok(())
}

#[rstest]
#[case::alias(
    ("pnpm-lock.yaml", "importers: {.: {}, apps/portfolio: {dependencies: {'@studio/ui': {specifier: 'npm:ui@1.0.0', version: ui@1.0.0}}}, packages/ui: {}}
snapshots: {ui@1.0.0: {}}"),
    &[]
)]
#[case::pnpm(
    ("pnpm-lock.yaml", "importers: {.: {}, apps/portfolio: {dependencies: {'@studio/ui': {specifier: 1.0.0, version: 1.0.0}}}, packages/ui: {}}
snapshots: {'@studio/ui@1.0.0': {}}"),
    &[]
)]
#[case::pnpm_with_a_peer_another_app_provides(
    ("pnpm-lock.yaml", r#"{"projects": {
            "apps/blog": {"dependencies": {"@studio/tokens": "workspace:*", "kit": "1.0.0"}},
            "apps/portfolio": {"dependencies": {"@studio/unrelated": "workspace:*", "kit": "1.0.0"}},
            "packages/tokens": {"name": "@studio/tokens"}, "packages/unrelated": {"name": "@studio/unrelated"}},
        "packages": {"kit@1.0.0": {"peerDependencies": {"theme": "*"}, "snapshots": [
            {"peerDependencies": {"theme": {"version": "link:packages/tokens"}}}, {"peerDependencies": {"theme": {"version": "link:packages/unrelated"}}}]}}}"#),
    &["packages/unrelated"]
)]
#[case::npm(
    ("package-lock.json", r#"{"packages":{"":{},"apps/portfolio":{"dependencies":{"@studio/ui":"1.0.0"}},"packages/ui":{},
        "node_modules/@studio/ui":{"link":true,"resolved":"packages/ui"},
        "apps/portfolio/node_modules/@studio/ui":{"version":"1.0.0"}}}"#),
    &[]
)]
#[case::bun(
    ("bun.lock", r#"{"workspaces":{"":{},"apps/portfolio":{"name":"portfolio","dependencies":{"@studio/ui":"1.0.0"}},"packages/ui":{"name":"@studio/ui"}},
        "packages":{"@studio/ui":["@studio/ui@workspace:packages/ui"],"portfolio/@studio/ui":["@studio/ui@1.0.0","",{}]}}"#),
    &[]
)]
#[case::bun_where_the_root_takes_the_name_of_a_member(
    ("bun.lock", r#"{"workspaces":{"":{"dependencies":{"@studio/ui":"1.0.0"}},"apps/portfolio":{"name":"portfolio","dependencies":{"@studio/ui":"1.0.0"}},"packages/ui":{"name":"@studio/ui"}},
        "packages":{"@studio/ui":["@studio/ui@1.0.0","",{}],"portfolio":["portfolio@workspace:apps/portfolio"]}}"#),
    &[]
)]
#[case::yarn(
    ("yarn.lock", r#"
"studio@workspace:.":
  resolution: "studio@workspace:."
"portfolio@workspace:apps/portfolio":
  resolution: "portfolio@workspace:apps/portfolio"
"@studio/ui@workspace:packages/ui":
  resolution: "@studio/ui@workspace:packages/ui"
"@studio/ui@npm:1.0.0":
  resolution: "@studio/ui@npm:1.0.0"
"#),
    &[]
)]
#[tokio::test]
async fn an_app_leaves_out_a_local_package_that_only_shares_a_name_with_what_it_uses(#[case] lock: (&str, &str), #[case] want: &[&str]) -> Result<(), Read> {
    let app = r#"{"name":"portfolio","dependencies":{"@studio/ui":"1.0.0"}}"#;
    let recipe = node("web/apps/portfolio", lock, &[("package.json", PINS), ("apps/portfolio/package.json", app), ("packages/ui/package.json", "")]).await?;
    assert_eq!(local(&recipe), [["apps/portfolio"].as_slice(), want].concat());
    Ok(())
}

#[rstest]
#[case::pnpm_with_a_catalog_that_names_another_package(
    ("pnpm-lock.yaml", r#"{"settings": {"catalogs": {"default": {"kit": {"specifier": "npm:foo@^1.0.0", "version": "1.0.0"}}}},
        "projects": {"apps/portfolio": {"dependencies": {"kit": "catalog:"}}, "packages/ui": {}},
        "packages": {"foo@1.0.0": {"dependencies": {"@studio/ui": "link:packages/ui"}}, "kit@1.0.0": {}}}"#),
    &["packages/ui"]
)]
#[case::pnpm_with_a_member_that_links_its_output(
    ("pnpm-lock.yaml", "importers: {apps/portfolio: {dependencies: {'@studio/ui': {specifier: 'workspace:*', version: 'link:../../packages/ui/dist'}}}, packages/ui: {publishDirectory: dist}}"),
    &["packages/ui"]
)]
#[case::bun_with_an_archive_the_root_puts_in_the_place_of_a_package(
    ("bun.lock", r#"{"workspaces":{"":{},"apps/portfolio":{"name":"portfolio","dependencies":{"pad":"^1.0.0"}}},
        "packages":{"pad":["pad@./vendor/pad-1.0.0.tgz",{}],"portfolio":["portfolio@workspace:apps/portfolio"]}}"#),
    &["vendor/pad-1.0.0.tgz"]
)]
#[case::bun_where_the_root_takes_the_name_of_the_app(
    ("bun.lock", r#"{"workspaces":{"":{"dependencies":{"@studio/ui":"1.0.0","portfolio":"1.0.0"}},
        "apps/portfolio":{"name":"portfolio","dependencies":{"@studio/ui":"workspace:*"}},"packages/ui":{"name":"@studio/ui"}},
        "packages":{"@studio/ui":["@studio/ui@1.0.0","",{}],"portfolio":["portfolio@1.0.0","",{}],"./portfolio/@studio/ui":["@studio/ui@workspace:packages/ui"]}}"#),
    &["packages/ui"]
)]
#[tokio::test]
async fn an_app_gets_the_local_packages_its_lockfile_leads_to(#[case] lock: (&str, &str), #[case] want: &[&str]) -> Result<(), Read> {
    let recipe = node("web/apps/portfolio", lock, &[("package.json", PINS)]).await?;
    assert_eq!(local(&recipe), [["apps/portfolio"].as_slice(), want].concat());
    Ok(())
}

#[rstest]
#[case::resolution_below_a_package("1.0.0", r#"{ "kit/pad": "file:./vendor/pad.tgz" }"#, &["vendor/pad.tgz"])]
#[case::resolution_below_another_package("1.0.0", r#"{ "tool/pad": "file:./vendor/pad.tgz" }"#, &[])]
#[case::resolution_of_another_range("1.0.0", r#"{ "pad@^2.0.0": "file:./vendor/pad.tgz" }"#, &[])]
#[case::patched_archive_of_a_catalog("patch:kit@file%3A./vendor/kit.tgz#~/patches/kit.patch", "{}", &["vendor/kit.tgz"])]
#[tokio::test]
async fn a_yarn_app_installs_the_archives_its_project_puts_in_the_place_of_packages(#[case] catalogued: &str, #[case] resolutions: &str, #[case] want: &[&str]) -> Result<(), Read> {
    let lock = r#"
"kit@file:./vendor/kit.tgz::locator=studio%40workspace%3A.":
  resolution: "kit@file:./vendor/kit.tgz#./vendor/kit.tgz::hash=ad8669&locator=studio%40workspace%3A."
"kit@npm:1.0.0":
  resolution: "kit@npm:1.0.0"
  dependencies:
    pad: "npm:^1.0.0"
"kit@patch:kit@file%3A./vendor/kit.tgz#~/patches/kit.patch":
  resolution: "kit@patch:kit@file%3A./vendor/kit.tgz%23./vendor/kit.tgz%3A%3Ahash=ad8669&locator=studio%2540workspace%253A.#~/patches/kit.patch::version=1.0.0&hash=449be2"
"pad@file:./vendor/pad.tgz::locator=studio%40workspace%3A.":
  resolution: "pad@file:./vendor/pad.tgz#./vendor/pad.tgz::hash=ad8669&locator=studio%40workspace%3A."
"pad@npm:^1.0.0":
  resolution: "pad@npm:1.0.0"
"portfolio@workspace:apps/portfolio":
  resolution: "portfolio@workspace:apps/portfolio"
"studio@workspace:.":
  resolution: "studio@workspace:."
"#;
    let root = format!(r#"{{ "packageManager": "yarn@4.19.0", "resolutions": {resolutions} }}"#);
    let settings = format!("catalog: {{ kit: '{catalogued}' }}");
    let app = r#"{ "name": "portfolio", "dependencies": { "kit": "catalog:" } }"#;
    let recipe = node("web/apps/portfolio", ("yarn.lock", lock), &[("package.json", &root), (".yarnrc.yml", &settings), ("apps/portfolio/package.json", app)]).await?;
    assert_eq!(local(&recipe), [["apps/portfolio"].as_slice(), want].concat());
    Ok(())
}

#[tokio::test]
async fn libraries_are_built_after_those_they_need_also_through_one_without_a_script() -> Result<(), Read> {
    let lock = "importers:
  apps/portfolio: {dependencies: {'@studio/ui': {specifier: 'workspace:*', version: 'link:../../packages/ui'}}}
  packages/tokens: {}
  packages/ui: {dependencies: {'@studio/unrelated': {specifier: 'workspace:*', version: 'link:../unrelated'}}}
  packages/unrelated: {dependencies: {'@studio/tokens': {specifier: 'workspace:*', version: 'link:../tokens'}}}";
    let built = r#"{ "scripts": { "build": "tsc" } }"#;
    let files = ["apps/portfolio", "packages/tokens", "packages/ui"].map(|folder| Path::new(folder).join("package.json").display().to_string());
    let build = node("web/apps/portfolio", ("pnpm-lock.yaml", lock), &files.each_ref().map(|file| (file.as_str(), built))).await?.build;
    let steps = format!("{build:?}");
    let places = ["/app/web/packages/tokens", "/app/web/packages/ui", "cd apps/portfolio"].map(|step| steps.find(step));
    assert!(places.iter().all(Option::is_some) && places.is_sorted(), "{steps}");
    assert_eq!((steps.matches("xargs").count(), steps.contains("/app/web/packages/unrelated")), (2, false), "{steps}");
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
    let files = [("uv.lock", lock), (".python-version", "3.14"), ("apps/api/.python-version", "3.15"), ("apps/tools/.python-version", "3.13")];
    let files = tree(&files);
    let recipe = read(Ecosystem::Python { folder: "apps/api".into() }, &files).await?;
    let installed = [".python-version", "apps/api/.python-version", "uv.lock", "vendor/client.whl"].map(str::to_owned);
    assert_eq!((recipe.dependencies.inputs.paths, recipe.build.inputs.paths), (installed.into(), ["apps/api".to_owned()].into()), "the lockfile with its wheels and settings, then the sources");
    assert_matches!(read(Ecosystem::Python { folder: "apps/tools".into() }, &files).await, Err(Read::Ecosystem(EcosystemError::Outside { path })) if path == Path::new("../external/other.whl"));
    Ok(())
}

#[tokio::test]
async fn hashed_requirements_bring_the_files_they_name_and_no_folder_named_like_a_distribution() -> Result<(), Read> {
    let files = [
        ("shop/requirements.txt", "-r requirements/base.txt\n./vendor/geo-1.0-py3-none-any.whl --hash=sha256:00\nredis==8.0 \\\n    --hash=sha256:00\n"),
        ("shop/requirements/base.txt", "--constraint=../constraints.txt\n-f wheels\n"),
        ("shop/constraints.txt", ""),
        ("shop/requirements/wheels/bar-1.0-py3-none-any.whl", ""),
        ("shop/vendor/geo-1.0-py3-none-any.whl", ""),
        ("shop/redis/__init__.py", ""),
    ];
    let recipe = read(Ecosystem::Python { folder: "shop".into() }, &tree(&files)).await?;
    let want = ["constraints.txt", "requirements.txt", "requirements/base.txt", "requirements/wheels", "vendor/geo-1.0-py3-none-any.whl"];
    assert_eq!(recipe.dependencies.inputs.paths, want.map(|path| format!("shop/{path}")).into());
    Ok(())
}

#[rstest]
#[case::section_of_an_install("[install]\nindex-url = https://pypi.acme.dev/simple\n", true)]
#[case::other_spelling("[global]\nExtra_Index_Url: https://pypi.acme.dev/simple\n", true)]
#[case::comment_and_other_options("[global]\n# index-url = https://pypi.acme.dev/simple\ntimeout = 60\n", false)]
#[tokio::test]
async fn an_index_uv_does_not_read_is_refused_by_its_file(#[case] settings: &str, #[case] is_refused: bool, #[values(("pylock.toml", "packages = []"), ("requirements.txt", ""))] lock: (&str, &str)) {
    let recipe = read(Ecosystem::Python { folder: "shop".into() }, &tree(&[("pip.conf", settings), lock])).await;
    match recipe {
        Err(Read::Ecosystem(EcosystemError::PipSetting { setting })) => assert!(is_refused && setting == "pip.conf", "{settings}"),
        other => assert!(!is_refused && other.is_ok(), "{settings}: {other:?}"),
    }
}

#[tokio::test]
async fn a_secret_for_pip_is_refused_where_uv_installs() -> Result<(), Box<dyn Error>> {
    let files = tree(&[("requirements.txt", "")]);
    let application = |secret: &str| Ok::<_, VariableError>(Application { project: String::new(), ecosystem: Ecosystem::Python { folder: PathBuf::new() }, secrets: [secret.parse()?].into(), .. });
    let asked = async |_: Evaluation<'_>| Err(EcosystemError::StaticPackages);
    application("UV_INDEX_ACME_PASSWORD")?.recipe(Purpose::Release, &files, asked).await?;
    let refused = application("PIP_INDEX_URL")?.recipe(Purpose::Release, &files, asked).await;
    assert_matches!(refused, Err(EcosystemError::PipSetting { setting }) if setting == "PIP_INDEX_URL");
    Ok(())
}

#[tokio::test]
async fn a_lock_file_of_pip_is_divided_into_the_packages_of_others_with_their_times_and_the_folders_it_names() -> Result<(), Box<dyn Error>> {
    let lock = r#"[[packages]]
name = "geo"
directory = { path = "../geo" }

[[packages]]
name = "pluggy"
wheels = [{ url = "https://files.example.com/pluggy-1.7.0-py3-none-any.whl", upload-time = 2026-10-15T09:50:56Z }]
"#;
    let files = [("shop/pylock.toml", lock), ("shop/pyproject.toml", ""), ("geo/pyproject.toml", "")];
    let Recipe { dependencies, build, .. } = read(Ecosystem::Python { folder: "shop".into() }, &tree(&files)).await?;
    let text = |inputs: &Inputs, name: &str| Ok::<_, Box<dyn Error>>(String::from_utf8(inputs.texts.get(name).ok_or_else(|| name.to_owned())?.clone())?);
    let (installed, linked) = (text(&dependencies.inputs, "shop/pylock.third-party.toml")?, text(&build.inputs, "shop/pylock.local.toml")?);
    assert!(installed.contains("upload-time = 2026-10-15T09:50:56Z") && !installed.contains("geo"), "{installed}");
    assert!(linked.contains("geo") && !linked.contains("pluggy"), "{linked}");
    Ok(())
}

#[rstest]
#[case::uv("uv.lock", r#"package = [{ name = "shop", source = { editable = "." } }]"#)]
#[case::poetry("poetry.lock", "")]
#[case::pylock("pylock.toml", "packages = []")]
#[case::requirements("requirements.txt", "")]
#[tokio::test]
async fn a_build_of_its_own_starts_from_the_same_python_packages_in_a_release_and_under_up(#[case] lockfile: &str, #[case] lock: &str) -> Result<(), EcosystemError> {
    let files = tree(&[(lockfile, lock), ("pyproject.toml", "[project]\nname = 'shop'\n[build-system]\nrequires = ['hatchling']"), ("shop/__init__.py", "")]);
    let recipe = async |purpose: Purpose, command: &[&str]| {
        let command = NEVec::try_from_vec(command.iter().map(|word| (*word).to_owned()).collect());
        let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Python { folder: PathBuf::new() }, command, .. };
        application.recipe(purpose, &files, async |_: Evaluation<'_>| Err(EcosystemError::StaticPackages)).await
    };
    let (released, developed) = (recipe(Purpose::Release, &["make"]).await?, recipe(Purpose::Development(Reaction::Restart), &["make"]).await?);
    assert_eq!((&released.dependencies, &released.installation), (&developed.dependencies, &developed.installation));
    assert_ne!(released.installation, recipe(Purpose::Release, &[]).await?.installation, "without a command, nothing uses them before they are packaged");
    Ok(())
}

#[rstest]
#[case::pnpm_9(
    "pnpm@12.23.0",
    V9,
    r#""dependencies": { "@studio/ui": "workspace:*", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#,
    &["vendor/foo"]
)]
#[case::pnpm_13_with_an_injected_member_and_another_name(
    "pnpm@12.23.0",
    V13,
    r#""dependencies": { "@studio/unrelated": "workspace:*", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "catalog:" },
        "optionalDependencies": { "ui": "workspace:@studio/ui@*" }"#,
    &["packages/unrelated", "vendor/foo"]
)]
#[case::npm(
    "npm@12.2.3",
    ("package-lock.json", include_str!("fixtures/node/package-lock.json")),
    r#""dependencies": { "@studio/ui": "../../packages/ui", "bar": "../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#,
    &["vendor/foo"]
)]
#[case::yarn(
    "yarn@4.19.0",
    ("yarn.lock", include_str!("fixtures/node/yarn.lock")),
    r#""dependencies": { "@studio/ui": "npm:1.0.0", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "portal:../../vendor/foo", "left-pad": "patch:left-pad@npm%3A1.3.0#~/patches/left-pad.patch" }"#,
    &["vendor/foo"]
)]
#[case::bun(
    "bun@1.5.0",
    ("bun.lock", include_str!("fixtures/node/bun.lock")),
    r#""dependencies": { "@studio/ui": "1.0.0", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#,
    &["vendor/foo"]
)]
#[tokio::test]
async fn a_node_app_installs_from_manifests_without_scripts_and_builds_from_the_source_it_reaches(
    #[case] manager: &str,
    #[case] lock: (&str, &str),
    #[case] dependencies: &str,
    #[case] local: &[&str],
) -> Result<(), Box<dyn Error>> {
    let (root, app) = (
        format!(r#"{{ "packageManager": "{manager}", "resolutions": {{ "pad": "file:./vendor/pad-1.0.0.tgz" }} }}"#),
        format!(r#"{{ "name": "portfolio", "scripts": {{ "postinstall": "generate" }}, {dependencies} }}"#),
    );
    let recipe = node("./web/apps/portfolio", lock, &[("package.json", &root), ("apps/portfolio/package.json", &app)]).await?;
    let Inputs { paths, texts, .. } = recipe.dependencies.inputs;
    let web = |paths: &[&str]| paths.iter().map(|path| format!("web/{path}")).collect::<BTreeSet<_>>();
    let manifest = |folder: &str| Path::new(folder).join("package.json").display().to_string();
    let folders = ["", "apps/portfolio", "packages/tokens", "packages/ui", "packages/unrelated"].iter().chain(local).map(|folder| manifest(folder)).collect::<Vec<_>>();
    let settings = [".npmrc", "pnpm-workspace.yaml", lock.0];
    let want = [
        web(&[settings.as_slice(), &["patches/left-pad.patch", "vendor/bar-1.0.0.tgz", "vendor/pad-1.0.0.tgz"]].concat()),
        web(&folders.iter().map(String::as_str).collect::<Vec<_>>()),
        web(&[settings.as_slice(), &["package.json", "tsconfig.base.json", "apps/portfolio", "packages/tokens", "packages/ui"], local].concat()),
    ];
    assert_eq!([paths, texts.keys().cloned().collect(), recipe.build.inputs.paths], want, "settings and manifests of the install, and linked source with the configuration beside it");
    let manifest = |bytes: &[u8]| serde_path_to_error::deserialize::<_, serde_json::Value>(&mut serde_json::Deserializer::from_slice(bytes));
    let installed = manifest(texts.get("web/apps/portfolio/package.json").ok_or("the manifest of the app")?)?;
    let mut declared = manifest(app.as_bytes())?;
    declared.as_object_mut().and_then(|manifest| manifest.remove("scripts")).ok_or("the scripts of the app")?;
    assert_eq!(installed, declared);
    Ok(())
}

#[tokio::test]
async fn a_crate_is_built_from_what_cargo_links_and_its_files_load_alone_with_every_member() -> Result<(), Box<dyn Error>> {
    let package = |name: &str, rest: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{rest}");
    let geo = r#"[dependencies]
common = { path = "../../../libs/common" }
[target.'cfg(unix)'.dev-dependencies]
testkit = { path = "../../tools/testkit" }
[build-dependencies]
codes = { path = "../../tools/codes" }
"#;
    let fixture = [
        ("libs/common/Cargo.toml", package("common", "[lib]\npath = \"common.rs\"\n[[bin]]\nname = \"inspect\"\n")),
        ("libs/common/common.rs", String::new()),
        ("libs/common/src/bin/inspect.rs", String::new()),
        ("shop/.cargo/config.toml", "[build]\ntarget-dir = \"out\"\n".to_owned()),
        ("shop/bacon.toml", String::new()),
        ("shop/Cargo.toml", package("site", "[workspace]\nmembers = [\"apps/*\", \"crates/*\"]\n[workspace.dependencies]\ngeo = { path = \"crates/geo\" }\n")),
        ("shop/src/lib.rs", String::new()),
        ("shop/apps/tiler/Cargo.toml", package("tiler", "[dependencies]\ngeo.workspace = true\n[dev-dependencies]\ncodes = { path = \"../../tools/codes\" }\n")),
        ("shop/apps/tiler/src/main.rs", String::new()),
        ("shop/crates/geo/Cargo.toml", package("geo", geo)),
        ("shop/crates/geo/src/lib.rs", String::new()),
        ("shop/crates/other/Cargo.toml", package("other", "[lib]\npath = \"lib/other.rs\"\n[[test]]\nname = \"it\"\n[dependencies]\ngeo.workspace = true\n")),
        ("shop/crates/other/lib/other.rs", String::new()),
        ("shop/crates/other/asset.txt", String::new()),
        ("shop/crates/other/src/bin/probe.rs", String::new()),
        ("shop/crates/other/tests/it.rs", String::new()),
        ("shop/tools/codes/Cargo.toml", package("codes", "")),
        ("shop/tools/codes/src/lib.rs", String::new()),
        ("shop/tools/testkit/Cargo.toml", package("testkit", "")),
        ("shop/tools/testkit/src/lib.rs", String::new()),
    ];
    let home = TempDir::new()?;
    let [whole, asked, part, image] = ["whole", "asked", "part", "image"].map(|name| home.path().join(name));
    for (path, text) in &fixture {
        wrote(&whole, path, text.as_bytes()).await?;
    }
    let resolved = async |folder: &Path, options: &[&str]| {
        let printed = shell(&folder.join("shop"), r#"cargo metadata --format-version 1 "$@""#, options).await?;
        Ok::<_, io::Error>(printed.replace(&folder.display().to_string(), "/app"))
    };
    let located = RefCell::new(Vec::new());
    let run = async |Evaluation { files, folder, command, .. }: Evaluation<'_>| {
        for (path, bytes) in files {
            wrote(&asked, path, bytes).await?;
        }
        let printed = shell(&asked.join(folder.trim_start_matches("/app/")), r#"exec "$@""#, &command.iter().map(String::as_str).collect::<Vec<_>>()).await?;
        located.replace(printed.lines().skip(1).filter_map(|line| line.split_once(' ')).map(|(package, _)| package.to_owned()).collect());
        Ok::<_, BuildError>(printed.replace(&asked.display().to_string(), "/app").into_bytes())
    };
    let recipe = async |folder: &str, purpose: Purpose, files: &BTreeMap<String, Vec<u8>>| {
        let application = Application { project: String::new(), ecosystem: Ecosystem::Rust { folder: folder.into(), binary: None }, .. };
        application.recipe(purpose, files, &run).await
    };
    let want = resolved(&whole, &[]).await?;
    let working = WorkingTree::read(&whole, None).await?;
    let held = working.manifests().await?;

    let released = recipe("./shop/apps/tiler", Purpose::Release, held).await?;
    assert_eq!(*located.borrow(), ["common@0.1.0"], "Cargo lists the members of the workspace by itself");
    let kinds =
        released.build.inputs.paths.iter().map(|path| Ok((existing(fs_err::metadata(whole.join(path)))?.is_some_and(|found| found.is_dir()), path.as_str()))).collect::<io::Result<Vec<_>>>()?;
    let folders = kinds.into_iter().filter(|(is_folder, _)| *is_folder).map(|(_, path)| path).collect::<Vec<_>>();
    assert_eq!(folders, ["libs/common", "shop/apps/tiler", "shop/crates/geo", "shop/tools/codes"], "through workspace and build tables, without what tests alone use");
    let (sources, Inputs { paths, texts, .. }) = (released.build.inputs.select(working.paths()), &released.dependencies.inputs);
    let is_captured = |path: &String| paths.contains(path) || sources.iter().any(|source| Path::new(path).starts_with(source));
    for (path, bytes) in texts.iter().chain(held.iter().filter(|(path, _)| is_captured(path))) {
        wrote(&part, path, bytes).await?;
    }
    assert_eq!(resolved(&part, &["--locked"]).await?, want, "the reduced tree keeps its configuration, each member and its targets under the same lockfile");

    let watched = recipe("./shop/apps/tiler", Purpose::Development(Reaction::Reload), held).await?;
    let Inputs { paths, texts, .. } = &watched.dependencies.inputs;
    for (path, bytes) in texts.iter().chain(held.iter().filter(|(path, _)| paths.contains(*path))) {
        wrote(&image, path, bytes).await?;
    }
    assert_eq!(resolved(&image, &["--locked"]).await?, want, "an image without a source file fetches what the lockfile names");
    let sources = watched.build.inputs.select(working.paths());
    let missing = working.paths().filter(|path| !sources.iter().any(|source| path.starts_with(source))).collect::<Vec<_>>();
    assert!(missing.is_empty(), "a watcher gets every crate of the workspace, without {missing:?}");

    let root = recipe("shop", Purpose::Release, held).await?.build.inputs.select(working.paths());
    let included = |path: &str| root.iter().any(|source| Path::new(path).starts_with(source));
    assert!(included("shop/src/lib.rs") && !included("shop/crates/other/asset.txt"), "the root crate excludes a nested member it does not build");

    wrote(&whole, "shop/crates/geo/tests/tiles.rs", b"").await?;
    let edited = recipe("./shop/apps/tiler", Purpose::Release, WorkingTree::read(&whole, None).await?.manifests().await?).await?;
    assert_eq!(edited.dependencies, released.dependencies, "a new test leaves compiled dependencies alone");
    Ok(())
}

#[rstest]
#[case::module_of_a_crate("Cargo.toml", "", "src/tiles.rs", false)]
#[case::program_of_a_crate("Cargo.toml", "", "src/bin/tiles.rs", true)]
#[case::build_script("Cargo.toml", "", "build.rs", true)]
#[case::file_of_a_dotnet_project("Api.csproj", "<Project/>", "Pages/Home.cs", false)]
#[case::lockfile_named_after_its_project("Api.csproj", "<Project/>", "packages.Api.lock.json", true)]
#[case::file_a_condition_names("Api.csproj", r#"<Project><PropertyGroup Condition="Exists('local.txt')"/></Project>"#, "local.txt", true)]
#[case::file_a_pattern_finds_outside_the_project("Api.csproj", r#"<Project><ItemGroup><Compile Include="../shared/**/*.cs"/></ItemGroup></Project>"#, "shared/Word.cs", true)]
#[tokio::test]
async fn a_new_file_asks_a_container_again_only_where_it_can_change_the_answer(#[case] manifest: &str, #[case] text: &str, #[case] added: &str, #[case] is_asked: bool) -> Result<(), String> {
    let key = async |files: &[(&str, &str)]| {
        let ecosystem = if manifest == "Cargo.toml" { Ecosystem::Rust { folder: ".".into(), binary: None } } else { Ecosystem::Dotnet { project: manifest.into() } };
        match read(ecosystem, &tree(files)).await {
            Err(Read::Asked { key, .. }) => Ok(key),
            other => Err(format!("{other:?}")),
        }
    };
    let files = [(manifest, text), ("Cargo.lock", LOCK), ("src/main.rs", "")];
    let before = key(&files).await?;
    assert_eq!(key(&[files.as_slice(), &[(added, "")]].concat()).await? != before, is_asked, "`{added}`");
    Ok(())
}

#[rstest]
#[case::folder_no_importer_names(
    "web/apps/blog",
    &[],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unlisted { folder, root } if folder == Path::new("web/apps/blog") && root == Path::new("web"))
)]
#[case::folder_outside_the_repository(
    "web/apps/portfolio",
    &[("pnpm-lock.yaml", "importers: {apps/portfolio: {dependencies: {geo: {specifier: 'link:../../../../geo', version: 'link:../../../../geo'}}}}")],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Outside { path } if path.ends_with("geo"))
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
    assert_eq!((read.toolchain.images.builder.reference.tag().and_then(|tag| tag.split('.').next()), read.toolchain.package_manager), (Some("24"), Some(Version::from(pnpm))), "{root}\n{app}");
    Ok(())
}

#[rstest]
#[case::no_version(|[_, newest]: [&semver::Version; 2]| (String::new(), Some(newest.clone())))]
#[case::patch_by_default_within_its_band(|[oldest, _]: [&semver::Version; 2]| (format!(r#""version": "{}.{}.{}""#, oldest.major, oldest.minor, oldest.patch / 100 * 100), Some(oldest.clone())))]
#[case::patch_past_its_band(|[oldest, _]: [&semver::Version; 2]| (requested(oldest, -100, "patch"), None))]
#[case::disable_at_a_version_no_image_holds(|[oldest, _]: [&semver::Version; 2]| (requested(oldest, -1, "disable"), None))]
#[case::latest_feature_past_its_band(|[oldest, _]: [&semver::Version; 2]| (requested(oldest, -100, "latestFeature"), Some(oldest.clone())))]
#[case::minor_never_past_its_major(|[oldest, _]: [&semver::Version; 2]| (requested(oldest, 100, "minor"), None))]
#[case::major_to_the_nearest_band_first(|[oldest, _]: [&semver::Version; 2]| (requested(oldest, -100, "major"), Some(oldest.clone())))]
#[case::major_past_its_major(|[oldest, newest]: [&semver::Version; 2]| (requested(oldest, 100, "major"), Some(newest.clone())))]
#[tokio::test]
async fn dotnet_sdk_is_the_offered_release_global_json_rolls_forward_to(#[case] row: fn([&semver::Version; 2]) -> (String, Option<semver::Version>)) -> Result<(), Box<dyn Error>> {
    let (sdk, want) = row(offered().await?.each_ref());
    let found = match read(Ecosystem::Dotnet { project: "Api.csproj".into() }, &dotnet(&sdk)).await {
        Err(Read::Asked { image, .. }) => Some(semver::Version::parse(image.parse::<Reference>()?.tag().ok_or("the SDK image's version")?)?),
        Err(Read::Ecosystem(EcosystemError::Unrolled { .. })) => None,
        other => return Err(format!("{other:?}").into()),
    };
    assert_eq!(found, want, "{sdk}");
    Ok(())
}

#[rstest]
#[case::no_requirement(|[oldest, _]: [&semver::Version; 2]| (String::new(), oldest.major, oldest.major))]
#[case::newest_major_allowed(|[oldest, _]: [&semver::Version; 2]| (requested(oldest, -100, "latestMajor"), oldest.major, oldest.major))]
#[case::newer_sdk_required(|[oldest, newest]: [&semver::Version; 2]| (requested(newest, 0, "patch"), oldest.major, newest.major))]
#[case::framework_without_an_sdk_of_its_own(|[oldest, newest]: [&semver::Version; 2]| (String::new(), oldest.major - 1, newest.major))]
#[tokio::test]
async fn an_app_is_built_by_the_sdk_of_its_target_framework_where_global_json_allows_it(#[case] row: fn([&semver::Version; 2]) -> (String, u64, u64)) -> Result<(), Box<dyn Error>> {
    let (sdk, framework, want) = row(offered().await?.each_ref());
    let graph = serde_json::json!({
        "projects": ["Api.csproj"], "imports": [], "references": [], "extensions": ["obj"], "intermediates": ["obj/Debug"], "aot": false,
        "runtime": { "folder": "/usr/share/dotnet", "framework": framework, "supported": false },
    });
    let api = Application { project: String::new(), ecosystem: Ecosystem::Dotnet { project: "Api.csproj".into() }, .. };
    let recipe = api.recipe(Purpose::Release, &dotnet(&sdk), async |_: Evaluation<'_>| serde_json::to_vec(&graph).map_err(|failure| BuildError::Io(failure.into()))).await?;
    let major = |image: &PinnedImage| semver::Version::parse(image.reference.tag()?).ok().map(|version| version.major);
    let BaseImages { builder, runtime } = &recipe.toolchain.images;
    assert_eq!([major(builder), major(runtime)], [Some(want); 2], "{sdk}");
    Ok(())
}

#[rstest]
#[case::nothing("", false)]
#[case::digit_first("1A", false)]
#[case::another_instruction("A\nRUN", false)]
#[case::platform_buildkit_sets("TARGETARCH", false)]
#[case::underscore_first("_A_1", true)]
fn a_name_no_variable_of_a_build_can_have_is_refused(#[case] name: &str, #[case] is_name: bool) {
    match name.parse::<VariableName>() {
        Ok(parsed) => assert!(is_name && parsed.to_string() == name, "`{name}` is taken as `{parsed}`"),
        Err(refused) => assert_matches!(refused, VariableError::Name { name: refused } if !is_name && refused == name),
    }
}

#[rstest]
#[case::none(&["package.json"], None)]
#[case::one(&["package.json", "bun.lock"], Some(PackageManager::Bun))]
fn a_folder_names_its_package_manager(#[case] files: &[&str], #[case] want: Option<PackageManager>) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    files.iter().try_for_each(|file| fs_err::write(folder.path().join(file), ""))?;
    assert_eq!(PackageManager::of(folder.path())?, want);
    Ok(())
}
