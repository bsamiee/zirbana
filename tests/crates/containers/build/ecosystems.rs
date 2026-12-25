use core::error::Error;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use cargo_metadata::MetadataCommand;
use futures::FutureExt;
use nodejs_semver::{Range, Version};
use oci_spec::distribution::Reference;
use rstest::rstest;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_build::ecosystems::dotnet::{Level, RollForward};
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Application, BuildError, BuildInputs, Ecosystem, EcosystemError};

use crate::wrote;

// --- [VALUES] --------------------------------------------------------------------------

const PATCHED: &str = "packages:\n  - apps/*\n  - packages/*\npatchedDependencies:\n  left-pad@1.3.0: patches/left-pad@1.3.0.patch\n";

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Read {
    #[error(transparent)]
    Ecosystem(#[from] EcosystemError),
    #[error("the reading asks {image}")]
    Asked { image: String },
}

fn snapshot<'text>(files: impl IntoIterator<Item = (&'text str, &'text str)>) -> BTreeMap<String, Vec<u8>> {
    files.into_iter().map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).collect()
}

fn set(paths: &[&str]) -> BTreeSet<String> { paths.iter().map(|&path| path.to_owned()).collect() }

fn read(ecosystem: Ecosystem, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<BuildInputs, Read> {
    let run = async |evaluation: Evaluation<'_>| Err(Read::Asked { image: evaluation.image.to_owned() });
    Application { project: String::new(), ecosystem, .. }.inputs(snapshot, run).now_or_never().unwrap_or_else(|| Err(Read::Asked { image: "nothing, and waits".to_owned() }))
}

fn node(folder: &str) -> Ecosystem { Ecosystem::Node { folder: folder.into() } }

fn crate_(folder: &str) -> Ecosystem { Ecosystem::Rust { folder: folder.into(), binary: None } }

fn project(file: &str) -> Ecosystem { Ecosystem::Dotnet { project: file.into() } }

fn workspace() -> BTreeMap<String, Vec<u8>> {
    const PNPM: &str = "---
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
    snapshot([
        ("package.json", r#"{ "name": "studio", "private": true, "packageManager": "pnpm@12.23.0" }"#),
        ("pnpm-workspace.yaml", "packages:\n  - apps/*\n  - packages/*\n"),
        ("pnpm-lock.yaml", PNPM),
        ("apps/portfolio/package.json", r#"{ "name": "portfolio", "version": "1.0.0", "dependencies": { "@studio/ui": "workspace:*" } }"#),
        ("packages/ui/package.json", r#"{ "name": "@studio/ui", "version": "1.0.0", "devDependencies": { "@studio/tokens": "workspace:^" } }"#),
        ("packages/tokens/package.json", r#"{ "name": "@studio/tokens", "version": "1.0.0" }"#),
        ("packages/unrelated/package.json", r#"{ "name": "@studio/unrelated", "version": "1.0.0", "dependencies": { "@studio/ui": "workspace:*" } }"#),
    ])
}

fn stated(mut snapshot: BTreeMap<String, Vec<u8>>, files: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
    snapshot.extend(files.iter().map(|&(path, text)| (path.to_owned(), text.as_bytes().to_vec())));
    snapshot
}

fn without(snapshot: BTreeMap<String, Vec<u8>>, path: &str) -> BTreeMap<String, Vec<u8>> { snapshot.into_iter().filter(|(held, _)| held != path).collect() }

fn solution(global: Option<&str>) -> BTreeMap<String, Vec<u8>> { snapshot(iter::chain([("apps/api/Api.csproj", "<Project />\n")], global.map(|text| ("global.json", text)))) }

fn injected() -> BTreeMap<String, Vec<u8>> {
    const LOCK: &str = "lockfileVersion: '9.0'

importers:

  .: {}

  apps/web:
    dependencies:
      '@s/ui':
        specifier: workspace:*
        version: file:packages/ui
      bar:
        specifier: file:../../vendor/bar-1.0.0.tgz
        version: file:vendor/bar-1.0.0.tgz
      foo:
        specifier: file:../../vendor/foo
        version: file:vendor/foo
      left-pad:
        specifier: 1.3.0
        version: 1.3.0
      renamed:
        specifier: workspace:@s/tokens@*
        version: link:../../packages/tokens

  packages/tokens: {}

  packages/ui:
    dependencies:
      '@s/tokens':
        specifier: workspace:*
        version: link:../tokens

  packages/unused: {}

packages:

  '@s/ui@file:packages/ui':
    resolution: {directory: packages/ui, type: directory}

  bar@file:vendor/bar-1.0.0.tgz:
    resolution: {integrity: sha512-AAAA, tarball: file:vendor/bar-1.0.0.tgz}
    version: 1.0.0

  foo@file:vendor/foo:
    resolution: {directory: vendor/foo, type: directory}

  left-pad@1.3.0:
    resolution: {integrity: sha512-AAAA}

snapshots:

  '@s/ui@file:packages/ui':
    dependencies:
      '@s/tokens': link:packages/tokens

  bar@file:vendor/bar-1.0.0.tgz: {}

  foo@file:vendor/foo:
    dependencies:
      '@s/tokens': link:packages/tokens

  left-pad@1.3.0: {}
";
    snapshot([
        ("package.json", r#"{ "name": "studio", "private": true, "packageManager": "pnpm@12.24.0" }"#),
        ("pnpm-workspace.yaml", "packages:\n  - apps/*\n  - packages/*\n"),
        ("pnpm-lock.yaml", LOCK),
        ("apps/web/package.json", r#"{ "name": "web", "version": "1.0.0" }"#),
        ("packages/ui/package.json", r#"{ "name": "@s/ui", "version": "1.0.0" }"#),
        ("packages/tokens/package.json", r#"{ "name": "@s/tokens", "version": "1.0.0" }"#),
        ("packages/unused/package.json", r#"{ "name": "@s/unused", "version": "1.0.0" }"#),
        ("vendor/foo/package.json", r#"{ "name": "foo", "version": "1.0.0" }"#),
        ("vendor/bar-1.0.0.tgz", "tarball"),
    ])
}

fn locked(manager: &str, lockfile: &str, text: &str) -> BTreeMap<String, Vec<u8>> {
    let files = snapshot([
        (lockfile, text),
        ("apps/portfolio/package.json", r#"{ "name": "portfolio", "version": "1.0.0" }"#),
        ("packages/tokens/package.json", r#"{ "name": "@studio/tokens", "version": "1.0.0" }"#),
        ("packages/ui/package.json", r#"{ "name": "@studio/ui", "version": "1.0.0" }"#),
        ("packages/unrelated/package.json", r#"{ "name": "@studio/unrelated", "version": "1.0.0" }"#),
        ("vendor/foo/package.json", r#"{ "name": "foo", "version": "1.0.0" }"#),
    ]);
    stated(files, &[("package.json", &format!(r#"{{ "name": "studio", "private": true, "packageManager": "{manager}" }}"#))])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::pnpm_links_through_dev_dependencies_and_leaves_dependents_out(
    node("./apps/portfolio"),
    stated(workspace(), &[("pnpm-workspace.yaml", PATCHED), (".npmrc", "auto-install-peers=true\n")]),
    "",
    [
        set(&[".npmrc", "package.json", "patches/left-pad@1.3.0.patch", "pnpm-lock.yaml", "pnpm-workspace.yaml"]),
        set(&["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json"]),
        set(&["apps/portfolio", "packages/tokens", "packages/ui"]),
    ],
)]
#[case::pnpm_workspace_below_the_repository_root(
    node("web/packages/ui"),
    workspace().into_iter().map(|(path, bytes)| (format!("web/{path}"), bytes)).collect(),
    "web",
    [
        set(&["web/package.json", "web/pnpm-lock.yaml", "web/pnpm-workspace.yaml"]),
        set(&["web/apps/portfolio/package.json", "web/packages/tokens/package.json", "web/packages/ui/package.json", "web/packages/unrelated/package.json"]),
        set(&["web/packages/tokens", "web/packages/ui"]),
    ],
)]
#[case::pnpm_file_folders_tarballs_and_injected_packages_before_the_install(
    node("./apps/web"),
    injected(),
    "",
    [
        set(&["package.json", "packages/ui/package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "vendor/bar-1.0.0.tgz", "vendor/foo/package.json"]),
        set(&["apps/web/package.json", "packages/tokens/package.json", "packages/ui", "packages/unused/package.json", "vendor/foo"]),
        set(&["apps/web", "packages/tokens"]),
    ],
)]
#[case::pnpm_uses_v13_project_graph_with_a_v9_boot_document(
    node("./apps/portfolio"),
    stated(workspace(), &[("pnpm-lock.yaml", r#"---
lockfileVersion: '9.0'
importers:
  .:
    packageManagerDependencies:
      pnpm: {specifier: 13.0.0-alpha.0, version: 13.0.0-alpha.0}
---
{
	"lockfileVersion": "13.0",
	"settings": {"catalogs": {"default": {"layout": "npm:layout-tools@1.0.0"}}},
	"projects": {
		".": {},
		"apps/portfolio": {"dependencies": {"ui": "workspace:@studio/ui@*", "@studio/tokens": {"specifier": "workspace:*", "injected": true}, "layout": "catalog:"}},
		"packages/ui": {"name": "@studio/ui", "optionalDependencies": {"schema": {"specifier": "file:../../schema.tgz", "version": "file:schema.tgz"}}},
		"packages/tokens": {},
		"packages/unrelated": {},
	},
	"packages": {
		"layout-tools@1.0.0": {"integrity": "sha512-AAAA"},
		"schema@file:schema.tgz": {"resolution": {"tarball": "file:schema.tgz"}, "integrity": "sha512-AAAA"},
		"@studio/tokens@file:packages/tokens": {},
	},
}
"#)]),
    "",
    [
        set(&["package.json", "packages/tokens/package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "schema.tgz"]),
        set(&["apps/portfolio/package.json", "packages/tokens", "packages/ui/package.json", "packages/unrelated/package.json"]),
        set(&["apps/portfolio", "packages/ui"]),
    ],
)]
#[case::npm_links_folders_and_reads_archives_and_patches(
    node("./apps/portfolio"),
    locked("npm@12.2.3", "package-lock.json", include_str!("fixtures/node/package-lock.json")),
    "",
    [
        set(&["package.json", "package-lock.json", "patches/left-pad.patch", "vendor/bar-1.0.0.tgz"]),
        set(&["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json", "vendor/foo/package.json"]),
        set(&["apps/portfolio", "packages/tokens", "packages/ui", "vendor/foo"]),
    ],
)]
#[case::yarn_binds_portals_and_archives_to_the_project_that_states_them(
    node("./apps/portfolio"),
    locked("yarn@4.19.0", "yarn.lock", include_str!("fixtures/node/yarn.lock")),
    "",
    [
        set(&["package.json", "yarn.lock", "patches/left-pad.patch", "vendor/bar-1.0.0.tgz"]),
        set(&["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json", "vendor/foo/package.json"]),
        set(&["apps/portfolio", "packages/tokens", "packages/ui", "vendor/foo"]),
    ],
)]
#[case::bun_copies_folders_and_reads_archives_and_patches(
    node("./apps/portfolio"),
    locked("bun@1.5.0", "bun.lock", include_str!("fixtures/node/bun.lock")),
    "",
    [
        set(&["package.json", "bun.lock", "patches/left-pad.patch", "vendor/bar-1.0.0.tgz", "vendor/foo/package.json"]),
        set(&["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json", "vendor/foo"]),
        set(&["apps/portfolio", "packages/tokens", "packages/ui"]),
    ],
)]
fn a_node_app_is_built_from_its_root_files_every_manifest_and_the_source_it_reaches(
    #[case] ecosystem: Ecosystem,
    #[case] snapshot: BTreeMap<String, Vec<u8>>,
    #[case] root: &str,
    #[case] paths: [BTreeSet<String>; 3],
) -> Result<(), Read> {
    let read = read(ecosystem, &snapshot)?;
    assert_eq!((read.root.as_str(), [read.files, read.manifests, read.sources]), (root, paths), "root, root files, manifests and sources");
    Ok(())
}

#[tokio::test]
async fn a_crate_is_built_from_what_cargo_links_and_its_files_load_alone_with_every_member() -> Result<(), Box<dyn Error>> {
    let manifest = |name: &str, rest: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{rest}");
    let tools = concat!(
        "\n[lib]\npath = \"lib/tools.rs\"\n\n[[bin]]\nname = \"tools\"\n\n[[bin]]\nname = \"probe\"\npath = \"probe.rs\"\n",
        "\n[[example]]\nname = \"demo\"\n\n[[test]]\nname = \"it\"\n\n[[bench]]\nname = \"speed\"\n",
    );
    let fixture = [
        ("Cargo.toml", manifest("site", "\n[workspace]\nmembers = [\"apps/*\", \"crates/*\"]\nexclude = [\"crates/legacy\"]\n\n[workspace.dependencies]\ngeo = { path = \"crates/geo\" }\n")),
        (".cargo/config.toml", "[net]\noffline = true\n".to_owned()),
        ("src/lib.rs", String::new()),
        ("apps/tiler/Cargo.toml", manifest("tiler", "\n[dependencies]\ngeo.workspace = true\n")),
        ("apps/tiler/src/main.rs", "fn main() {}\n".to_owned()),
        ("crates/geo/Cargo.toml", manifest("geo", "\n[target.'cfg(unix)'.dev-dependencies]\ntestkit = { path = \"../../tools/testkit\" }\n")),
        ("crates/geo/src/lib.rs", String::new()),
        ("crates/other/Cargo.toml", manifest("other", "\n[dependencies]\ngeo = { path = \"../geo\" }\n")),
        ("crates/other/src/lib.rs", String::new()),
        ("crates/tools/Cargo.toml", manifest("tools", tools)),
        ("crates/tools/lib/tools.rs", String::new()),
        ("crates/tools/probe.rs", "fn main() {}\n".to_owned()),
        ("crates/tools/src/bin/tools.rs", "fn main() {}\n".to_owned()),
        ("crates/tools/examples/demo.rs", "fn main() {}\n".to_owned()),
        ("crates/tools/tests/it.rs", String::new()),
        ("crates/tools/benches/speed.rs", "fn main() {}\n".to_owned()),
        ("crates/legacy/Cargo.toml", manifest("legacy", "\n[workspace]\n")),
        ("crates/legacy/src/lib.rs", String::new()),
        ("tools/testkit/Cargo.toml", manifest("testkit", "")),
        ("tools/testkit/src/lib.rs", String::new()),
        ("README.md", "Not a manifest\n".to_owned()),
    ];
    let [whole, asked, part] = [TempDir::new()?, TempDir::new()?, TempDir::new()?];
    for (path, text) in &fixture {
        wrote(whole.path(), path, text.as_bytes()).await?;
    }
    let targets = |folder: &TempDir, options: &[&str]| {
        let graph = MetadataCommand::new().current_dir(folder.path()).other_options(options.iter().map(|&option| option.to_owned()).collect::<Vec<_>>()).exec()?;
        let relative = |path: &cargo_metadata::camino::Utf8Path| path.strip_prefix(&graph.workspace_root).map(ToString::to_string);
        let members = graph
            .workspace_packages()
            .into_iter()
            .flat_map(|package| package.targets.iter().map(move |target| Ok((relative(&package.manifest_path)?, format!("{:?}", target.kind), target.name.clone(), relative(&target.src_path)?))));
        members.collect::<Result<BTreeSet<_>, Box<dyn Error>>>()
    };
    let resolved = targets(&whole, &[])?;
    let lock = fs_err::read(whole.path().join("Cargo.lock"))?;
    let held = iter::chain(snapshot(fixture.iter().map(|(path, text)| (*path, text.as_str()))), [("Cargo.lock".to_owned(), lock)]).collect::<BTreeMap<_, _>>();
    let run = async |Evaluation { files, command, .. }: Evaluation<'_>| {
        for (path, bytes) in files {
            wrote(asked.path(), path, bytes).await.map_err(BuildError::from)?;
        }
        let (program, arguments) = command.split_first().ok_or_else(|| std::io::Error::other("a command"))?;
        let output = Command::new(program).args(arguments).current_dir(asked.path()).output().await?;
        Ok::<_, BuildError>(String::from_utf8_lossy(&output.stdout).replace(&asked.path().display().to_string(), "/repo").into_bytes())
    };
    let read = Application { project: String::new(), ecosystem: crate_("./apps/tiler"), .. }.inputs(&held, run).await?;
    assert_eq!(read.sources, set(&["apps/tiler", "crates/geo", "tools/testkit"]), "through workspace, dev and target tables");
    let is_kept = |path: &String| read.files.contains(path) || read.manifests.contains(path) || read.sources.iter().any(|source| path.starts_with(&format!("{source}/")));
    for (path, bytes) in held.iter().filter(|(path, _)| is_kept(path)) {
        wrote(part.path(), path, bytes).await?;
    }
    for stub in &read.placeholders {
        wrote(part.path(), stub, b"").await?;
    }
    assert_eq!(targets(&part, &["--locked"])?, resolved, "the reduced tree keeps each member and its targets under the same lockfile");
    Ok(())
}

#[rstest]
#[case::pnpm_folder_no_importer_names(
    node("./apps/blog"),
    workspace(),
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unlisted { folder, root } if folder == Path::new("apps/blog") && root.as_os_str().is_empty())
)]
#[case::pnpm_no_lockfile_at_or_above(
    node("./apps/portfolio"),
    without(workspace(), "pnpm-lock.yaml"),
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unlocked { folder, .. } if folder == Path::new("apps/portfolio"))
)]
#[case::node_range_no_pin_admits(
    node("./apps/portfolio"),
    stated(workspace(), &[("apps/portfolio/package.json", r#"{ "name": "portfolio", "engines": { "node": ">=1000" } }"#)]),
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unsatisfied { path, tool: "Node", range: _ } if path == Path::new("apps/portfolio/package.json"))
)]
#[case::pnpm_package_manager_with_no_exact_version(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "name": "studio", "packageManager": "pnpm@^12" }"#)]),
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { path, field: "packageManager" } if path == Path::new("package.json"))
)]
#[case::dev_engines_name_another_manager(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "packageManager": "pnpm@12.23.0", "devEngines": { "packageManager": { "name": "npm", "version": "^11" } } }"#)]),
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { path, field: "devEngines.packageManager" } if path == Path::new("package.json"))
)]
#[case::dev_engines_range_its_lockfile_records_no_version_of(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "^13" } } }"#)]),
    |refused: &EcosystemError| matches!(
        refused,
        EcosystemError::Unsatisfied { path, tool: "pnpm", range } if path == Path::new("package.json") && Range::parse("^13").is_ok_and(|stated| **range == stated)
    )
)]
fn closure_no_workspace_reads_is_refused_naming_its_cause(#[case] ecosystem: Ecosystem, #[case] snapshot: BTreeMap<String, Vec<u8>>, #[case] refused: fn(&EcosystemError) -> bool) {
    let read = read(ecosystem, &snapshot);
    assert_matches!(&read, Err(Read::Ecosystem(error)) if refused(error), "the reading's refusal");
}

#[test]
fn node_and_pnpm_are_the_newest_pins_the_apps_manifests_admit_else_the_workspaces() -> Result<(), Box<dyn Error>> {
    let read = |own: Option<&str>, above: Option<&str>| {
        let engines = |range: Option<&str>| match range {
            Some(stated) => format!(r#", "engines": {{ "node": "{stated}" }}"#),
            None => String::new(),
        };
        let app = format!(r#"{{ "name": "portfolio", "packageManager": "yarn@4.5.0"{} }}"#, engines(own));
        let root = format!(r#"{{ "name": "studio", "packageManager": "pnpm@11.4.2+sha512.{}"{} }}"#, "0f".repeat(64), engines(above));
        read(node("./apps/portfolio"), &stated(workspace(), &[("apps/portfolio/package.json", &app), ("package.json", &root)]))
    };
    let newest = read(None, None)?;
    let version = |image: &str| -> Result<Version, Box<dyn Error>> {
        let reference: Reference = image.parse()?;
        let tag = reference.tag().ok_or("an image version tag")?;
        Ok(Version::parse(tag.strip_suffix("-trixie-slim").ok_or("the build image's variant")?)?)
    };
    let newest_node = version(&newest.images.builder.reference)?;
    let below = format!("<{}", newest_node.major());
    let older = read(Some(&below), Some(">=0"))?;
    let older_node = version(&older.images.builder.reference)?;
    assert_eq!(read(Some(">=0"), None)?.images, older.images, "a stable range excludes the current alpha");
    assert!(older_node < newest_node && Range::parse(&below)?.satisfies(&older_node), "the app's range over the workspace's: {:?}", older.images);
    assert_eq!(read(None, Some(&below))?.images, older.images, "the workspace's range where the app states none");
    assert_eq!(newest.package_manager, Some(Version::from((11, 4, 2))), "the build installs the pnpm the root's `packageManager` names, its hash left off, and a member's is not read");
    Ok(())
}

#[rstest]
#[case::range_takes_the_version_its_lockfile_records(r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "^12.20.0" } } }"#, (12, 23, 0))]
#[case::dev_engines_governs_where_both_are_stated(
    r#"{ "packageManager": "pnpm@11.4.2", "devEngines": { "packageManager": { "name": "pnpm", "version": "^12.20.0" } } }"#,
    (12, 23, 0)
)]
#[case::listed_pnpm_entry_after_another_managers(
    r#"{ "devEngines": { "packageManager": [{ "name": "npm", "version": "^11" }, { "name": "pnpm", "version": "^12.20.0" }] } }"#,
    (12, 23, 0)
)]
#[case::exact_version_the_lockfile_records_not(r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "12.24.0" } } }"#, (12, 24, 0))]
fn pnpm_is_the_release_pnpm_itself_switches_to_for_its_workspace(#[case] root: &str, #[case] want: (u64, u64, u64)) -> Result<(), Read> {
    let read = read(node("./apps/portfolio"), &stated(workspace(), &[("package.json", root)]))?;
    assert_eq!(read.package_manager, Some(Version::from(want)), "{root}");
    Ok(())
}

#[rstest]
#[case::no_global_json(None, [11, 0, 1])]
#[case::patch_by_default_within_its_band(Some(r#"{ "sdk": { "version": "10.0.400" } }"#), [10, 0, 4])]
#[case::latest_feature_past_its_band(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "latestFeature" } }"#), [10, 0, 4])]
#[case::major_to_the_next_band_first(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "major" } }"#), [10, 0, 4])]
#[case::major_past_its_major(Some(r#"{ "sdk": { "version": "10.0.500", "rollForward": "major" } }"#), [11, 0, 1])]
fn dotnet_sdk_is_the_band_global_json_rolls_forward_to(#[case] global: Option<&str>, #[case] band: [u64; 3]) -> Result<(), Box<dyn Error>> {
    let Err(Read::Asked { image }) = read(project("./apps/api/Api.csproj"), &solution(global)) else { return Err("no SDK is asked".into()) };
    let reference: Reference = image.parse()?;
    let semver::Version { major, minor, patch, .. } = semver::Version::parse(reference.tag().ok_or("the SDK image's version")?)?;
    assert_eq!([major, minor, patch / 100], band, "the catalog pins SDK bands 10.0.4xx and 11.0.1xx, chosen by .NET's `rollForward` rules");
    Ok(())
}

#[rstest]
#[case::patch_with_no_pin_in_its_band(r#"{ "sdk": { "version": "10.0.100" } }"#, semver::Version::new(10, 0, 100), RollForward::Nearest(Level::Patch))]
#[case::disable_at_a_version_no_pin_holds(r#"{ "sdk": { "version": "10.0.403", "rollForward": "disable" } }"#, semver::Version::new(10, 0, 403), RollForward::Disable)]
#[case::latest_minor_above_every_pin(r#"{ "sdk": { "version": "11.1.100", "rollForward": "latestMinor" } }"#, semver::Version::new(11, 1, 100), RollForward::Latest(Level::Minor))]
fn dotnet_sdk_no_pin_satisfies_is_refused_with_its_version_and_roll(#[case] global: &str, #[case] stated: semver::Version, #[case] rolled: RollForward) {
    let read = read(project("./apps/api/Api.csproj"), &solution(Some(global)));
    assert_matches!(read, Err(Read::Ecosystem(EcosystemError::Unrolled { path, version, roll })) if path == Path::new("global.json") && version == stated && roll == rolled, "{global}");
}
