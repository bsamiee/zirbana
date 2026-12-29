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
use zirbana_build::{Application, BaseImages, BuildError, BuildInputs, Content, Ecosystem, EcosystemError, Inputs, Purpose, Reaction, VariableName, WorkingTree};
use zirbana_registry::PinnedImage;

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
    Application { project: String::new(), ecosystem, .. }.inputs(Purpose::Release, files, async |evaluation: Evaluation<'_>| Err(Read::Asked(evaluation.image.reference.whole()))).await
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
    let found = WorkingTree::read(home.path(), None).await?.discover(Some(&Path::new(".").join(&path))).await?;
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
    let files = [("uv.lock", lock), (".python-version", "3.14"), ("apps/api/.python-version", "3.15"), ("apps/tools/.python-version", "3.13")];
    let files = files.map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).into();
    let inputs = read(Ecosystem::Python { folder: "apps/api".into() }, &files).await?;
    assert_eq!(inputs.sources, BTreeSet::from(["apps/api", "vendor/client.whl"].map(str::to_owned)));
    let pins = inputs.dependencies.paths.iter().filter(|path| path.ends_with(".python-version")).map(String::as_str).collect::<Vec<_>>();
    assert_eq!(pins, [".python-version", "apps/api/.python-version"], "the release uv reads for the member");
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
    let inputs = read(Ecosystem::Python { folder: "shop".into() }, &files.map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).into()).await?;
    let want = ["constraints.txt", "requirements.txt", "requirements/base.txt", "requirements/wheels", "vendor/geo-1.0-py3-none-any.whl"];
    assert_eq!(inputs.dependencies.paths, want.map(|path| format!("shop/{path}")).into());
    Ok(())
}

#[tokio::test]
async fn a_lock_file_of_pip_keeps_its_times_without_the_folders_it_names() -> Result<(), Box<dyn Error>> {
    let lock = r#"[[packages]]
name = "geo"
directory = { path = "../geo" }

[[packages]]
name = "pluggy"
wheels = [{ url = "https://files.example.com/pluggy-1.7.0-py3-none-any.whl", upload-time = 2026-10-15T09:50:56Z }]
"#;
    let files = [("shop/pylock.toml", lock), ("shop/pyproject.toml", ""), ("geo/pyproject.toml", "")];
    let inputs = read(Ecosystem::Python { folder: "shop".into() }, &files.map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).into()).await?;
    let installed = str::from_utf8(inputs.dependencies.texts.get("shop/pylock.toml").ok_or("the lock file of the install")?)?;
    assert!(installed.contains("upload-time = 2026-10-15T09:50:56Z") && !installed.contains("geo"), "{installed}");
    Ok(())
}

#[rstest]
#[case::pnpm_9("pnpm@12.23.0", V9, r#""dependencies": { "@studio/ui": "workspace:*", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#, "vendor/foo")]
#[case::pnpm_13_with_an_injected_member_and_another_name(
    "pnpm@12.23.0",
    V13,
    r#""dependencies": { "@studio/unrelated": "workspace:*", "bar": "file:../../vendor/bar-1.0.0.tgz" }, "optionalDependencies": { "design": "workspace:@studio/ui@*" }"#,
    "packages/unrelated"
)]
#[case::npm(
    "npm@12.2.3",
    ("package-lock.json", include_str!("fixtures/node/package-lock.json")),
    r#""dependencies": { "@studio/ui": "../../packages/ui", "bar": "../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#,
    "vendor/foo"
)]
#[case::yarn(
    "yarn@4.19.0",
    ("yarn.lock", include_str!("fixtures/node/yarn.lock")),
    r#""dependencies": { "@studio/ui": "npm:1.0.0", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "portal:../../vendor/foo", "left-pad": "patch:left-pad@npm%3A1.3.0#~/patches/left-pad.patch" }"#,
    "vendor/foo"
)]
#[case::bun(
    "bun@1.5.0",
    ("bun.lock", include_str!("fixtures/node/bun.lock")),
    r#""dependencies": { "@studio/ui": "1.0.0", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#,
    "vendor/foo"
)]
#[tokio::test]
async fn a_node_app_installs_from_manifests_without_scripts_and_builds_from_the_source_it_reaches(
    #[case] manager: &str,
    #[case] lock: (&str, &str),
    #[case] dependencies: &str,
    #[case] local: &str,
) -> Result<(), Box<dyn Error>> {
    let (root, app) = (format!(r#"{{ "packageManager": "{manager}" }}"#), format!(r#"{{ "name": "portfolio", "scripts": {{ "postinstall": "generate" }}, {dependencies} }}"#));
    let read = node("./web/apps/portfolio", lock, &[("package.json", &root), ("apps/portfolio/package.json", &app)]).await?;
    let web = |paths: &[&str]| paths.iter().map(|path| format!("web/{path}")).collect::<BTreeSet<_>>();
    let manifest = |folder: &str| Path::new(folder).join("package.json").display().to_string();
    let folders = ["", "apps/portfolio", "packages/tokens", "packages/ui", "packages/unrelated", local].map(manifest);
    let settings = [".npmrc", "pnpm-workspace.yaml", lock.0];
    let reduced = read.dependencies.texts.keys().cloned().collect();
    let want = [
        web(&[settings.as_slice(), &["patches/left-pad.patch", "vendor/bar-1.0.0.tgz"]].concat()),
        web(&folders.each_ref().map(String::as_str)),
        web(&[settings.as_slice(), &["package.json", "tsconfig.base.json"]].concat()),
        web(&["apps/portfolio", "packages/tokens", "packages/ui", local]),
    ];
    assert_eq!([read.dependencies.paths, reduced, read.build.paths, read.sources], want, "settings and manifests of the install, configuration beside the source, and linked source");
    let manifest = |bytes: &[u8]| serde_path_to_error::deserialize::<_, serde_json::Value>(&mut serde_json::Deserializer::from_slice(bytes));
    let installed = manifest(read.dependencies.texts.get("web/apps/portfolio/package.json").ok_or("the manifest of the app")?)?;
    let mut declared = manifest(app.as_bytes())?;
    declared.as_object_mut().and_then(|manifest| manifest.remove("scripts")).ok_or("the scripts of the app")?;
    assert_eq!(installed, declared);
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
    let [whole, asked, part, image] = ["whole", "asked", "part", "image"].map(|name| home.path().join(name));
    for (path, text) in &fixture {
        wrote(&whole, path, text.as_bytes()).await?;
    }
    let resolved = async |folder: &Path, options: &[&str]| {
        let printed = shell(folder, r#"cargo metadata --format-version 1 "$@""#, options).await?;
        Ok::<_, io::Error>(printed.replace(&folder.display().to_string(), "/app"))
    };
    let want = resolved(&whole, &[]).await?;
    let working = WorkingTree::read(&whole, None).await?;
    let held = working.manifests().await?;
    let run = async |Evaluation { files, command, .. }: Evaluation<'_>| {
        for (path, bytes) in files {
            wrote(&asked, path, bytes).await?;
        }
        let printed = shell(&asked, r#"exec "$@""#, &command.iter().map(String::as_str).collect::<Vec<_>>()).await?;
        Ok::<_, BuildError>(printed.replace(&asked.display().to_string(), "/app").into_bytes())
    };
    let ecosystem = Ecosystem::Rust { folder: "./apps/tiler".into(), binary: None };
    let read = Application { project: String::new(), ecosystem, .. }.inputs(Purpose::Release, held, &run).await?;
    assert_eq!(read.sources, ["apps/tiler", "crates/geo", "tools/codes"].map(str::to_owned).into(), "through workspace and build tables, without what tests alone use");
    let is_kept = |path: &String| {
        [&read.dependencies, &read.build].iter().any(|kept| kept.paths.contains(path) || kept.texts.contains_key(path)) || read.sources.iter().any(|source| Path::new(path).starts_with(source))
    };
    for (path, bytes) in held.iter().filter(|(path, _)| is_kept(path)) {
        wrote(&part, path, bytes).await?;
    }
    assert_eq!(resolved(&part, &["--locked"]).await?, want, "the reduced tree keeps its configuration, each member and its targets under the same lockfile");
    let watched = Application { project: String::new(), ecosystem: Ecosystem::Rust { folder: "./apps/tiler".into(), binary: None }, .. };
    let Inputs { paths, texts } = watched.inputs(Purpose::Development(Reaction::Reload), held, &run).await?.dependencies;
    for (path, bytes) in held.iter().filter(|(path, _)| paths.contains(*path)).chain(&texts) {
        wrote(&image, path, bytes).await?;
    }
    assert_eq!(resolved(&image, &["--locked"]).await?, want, "an image without a source file fetches what the lockfile names");
    let root = Application { project: String::new(), ecosystem: Ecosystem::Rust { folder: ".".into(), binary: None }, .. }.inputs(Purpose::Release, held, run).await?;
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
    assert_eq!((read.toolchain.images.builder.reference.tag().and_then(|tag| tag.split('.').next()), read.toolchain.package_manager), (Some("24"), Some(Version::from(pnpm))), "{root}\n{app}");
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
#[case::no_requirement("", 10, 10)]
#[case::newest_major_allowed(r#""version": "10.0.100", "rollForward": "latestMajor""#, 10, 10)]
#[case::newer_sdk_required(r#""version": "11.0.100""#, 10, 11)]
#[case::framework_without_a_pinned_sdk("", 9, 11)]
#[tokio::test]
async fn an_app_is_built_by_the_sdk_of_its_target_framework_where_global_json_allows_it(
    #[case] sdk: &str,
    #[case] framework: u64,
    #[case] want: u64,
    #[values(Purpose::Release, Purpose::Development(Reaction::Restart), Purpose::Development(Reaction::Reload))] purpose: Purpose,
) -> Result<(), Box<dyn Error>> {
    let files = BTreeMap::from([("Api.csproj".to_owned(), Vec::new()), ("global.json".to_owned(), format!(r#"{{ "sdk": {{ {sdk} }} }}"#).into_bytes())]);
    let graph = serde_json::json!({
        "projects": ["/app/Api.csproj"], "imports": [], "references": [], "extensions": ["/app/obj/"], "intermediates": ["/app/obj/Debug/"], "aot": false,
        "runtime": { "folder": "/usr/share/dotnet", "framework": framework, "supported": false },
    });
    let api = Application { project: String::new(), ecosystem: Ecosystem::Dotnet { project: "Api.csproj".into() }, .. };
    let inputs = api.inputs(purpose, &files, async |_: Evaluation<'_>| serde_json::to_vec(&graph).map_err(|failure| BuildError::Io(failure.into()))).await?;
    let major = |image: &PinnedImage| semver::Version::parse(image.reference.tag()?).ok().map(|version| version.major);
    let BaseImages { builder, runtime } = &inputs.toolchain.images;
    assert_eq!([major(builder), major(runtime)], [Some(want); 2]);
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
