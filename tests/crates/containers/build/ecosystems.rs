use core::cell::RefCell;
use core::error::Error;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use cargo_metadata::MetadataCommand;
use futures::FutureExt;
use nodejs_semver::{Range, Version};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Platform};
use rawzip::ZipArchiveWriter;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::ecosystems::dotnet::RollForward;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Application, BuildInputs, Ecosystem, EcosystemError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const UV: &str = "ghcr.io/astral-sh/uv:0.14.0-trixie-slim@sha256:0b87012c8205662b20c0bd21ac93d06455e7b1d44a2c9a07ff41c02c397ce7c8";

const DEBIAN: &str = "public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0";

const PATCHED: &str = "packages:\n  - apps/*\n  - packages/*\npatchedDependencies:\n  left-pad@1.3.0: patches/left-pad@1.3.0.patch\n";

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Read {
    #[error(transparent)]
    Ecosystem(#[from] EcosystemError),
    #[error("the reading ran `{command}`, which no answer of this case serves")]
    Ran { command: String },
    #[error("the reading waited, where each command here is answered at once")]
    Waited,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn snapshot<'text>(files: impl IntoIterator<Item = (&'text str, &'text str)>) -> BTreeMap<String, Vec<u8>> {
    files.into_iter().map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).collect()
}

fn set(paths: &[&str]) -> BTreeSet<String> { paths.iter().map(|&path| path.to_owned()).collect() }

fn paired(first: &str, second: &[u8]) -> Vec<u8> { [first.as_bytes(), &[0], second].concat() }

fn read(ecosystem: Ecosystem, snapshot: &BTreeMap<String, Vec<u8>>, answer: impl Fn(&[String]) -> Option<Vec<u8>>) -> Result<(BuildInputs, Vec<(String, BTreeSet<String>)>), Read> {
    let offered = RefCell::new(Vec::new());
    let run = async |Evaluation { image, files, folder, command }: Evaluation<'_>| {
        let printed = answer(&command).ok_or_else(|| Read::Ran { command: format!("{command:?} in {image}") })?;
        offered.borrow_mut().push((folder, files.keys().map(|&path| path.to_owned()).collect()));
        Ok::<_, Read>(printed)
    };
    let inputs = Application { project: String::new(), ecosystem, .. }.inputs(snapshot, run).now_or_never().ok_or(Read::Waited)??;
    Ok((inputs, offered.into_inner()))
}

const fn ran(_: &[String]) -> Option<Vec<u8>> { None }

fn uv(command: &[String]) -> Option<Vec<u8>> {
    const MEMBERS: &str = "/repo/services\n/repo/services/apps/ingest\n/repo/services/apps/web\n/repo/services/packages/lib\n/repo/services/packages/other\n";
    match command.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["sh", "-ec", script, "sh", folder, package] if script.contains("uv workspace list --paths") && script.contains("uv export --package") => {
            if !MEMBERS.lines().any(|line| line == *folder) {
                return Some(MEMBERS.as_bytes().to_vec());
            }
            let exported = match *package {
                "ingest" => include_str!("fixtures/uv-ingest.pylock.toml"),
                "web" => include_str!("fixtures/uv-web.pylock.toml"),
                _ => return None,
            };
            Some(paired(MEMBERS, exported.as_bytes()))
        }
        _ => None,
    }
}

fn cargo(command: &[String]) -> Option<Vec<u8>> {
    match command.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["sh", "-ec", script, "sh", "tiler@0.1.0"] if script.contains("cargo pkgid") => Some(b"path+file:///repo/apps/tiler#0.1.0\n".to_vec()),
        _ => None,
    }
}

fn sdk(command: &[String]) -> Option<Vec<u8>> {
    let invocation = command.iter().map(String::as_str).collect::<Vec<_>>();
    let ["sh", "-ec", script, "sh", "/repo/apps/api/Api.csproj"] = invocation.as_slice() else { return None };
    script.contains("-target:GenerateRestoreGraphFile").then_some(())?;
    let graph = include_str!("fixtures/dotnet-graph.json");
    if script.contains("ProjectImports=ZipFile") {
        let mut archive = ZipArchiveWriter::new(Vec::new());
        for path in [r"\repo\Directory.Build.props", r"\repo\build\common.targets"] {
            let (entry, config) = archive.new_file(path).start().ok()?;
            let (entry, descriptor) = config.wrap(entry).finish().ok()?;
            entry.finish(descriptor).ok()?;
        }
        Some(paired(graph, &archive.finish().ok()?))
    } else {
        Some(graph.as_bytes().to_vec())
    }
}

fn node(folder: &str) -> Ecosystem { Ecosystem::Node { folder: folder.into() } }

fn python(folder: &str) -> Ecosystem { Ecosystem::Python { folder: folder.into() } }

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

fn services() -> BTreeMap<String, Vec<u8>> {
    const DEPENDENCY: &str = "dependencies = [\"lib\"]\n\n[tool.uv.sources]\nlib = {workspace = true}\n";
    const PACKAGED: &str = "\n[build-system]\nrequires = [\"uv_build>=0.14,<0.15\"]\nbuild-backend = \"uv_build\"\n";
    const VIRTUAL: &str = "\n[tool.uv]\npackage = false\n";
    let projects = [
        ("pyproject.toml", "studio", "", concat!("\n[tool.uv.workspace]\nmembers = [\"apps/*\", \"packages/*\"]\n", "\n[tool.uv]\npackage = false\n")),
        ("apps/ingest/pyproject.toml", "ingest", DEPENDENCY, PACKAGED),
        ("apps/web/pyproject.toml", "web", DEPENDENCY, VIRTUAL),
        ("packages/lib/pyproject.toml", "lib", "", PACKAGED),
        ("packages/other/pyproject.toml", "other", "", PACKAGED),
    ];
    let files = snapshot([
        ("services/.python-version", "3.14\n"),
        ("services/uv.lock", include_str!("fixtures/uv-services.lock")),
        ("services/apps/ingest/src/ingest/__init__.py", "def main(): pass\n"),
        ("services/README.md", "Not a manifest\n"),
        ("pyproject.toml", "[project]\nname = \"outside\"\n"),
    ]);
    let manifests = projects
        .map(|(path, name, depends, tail)| (format!("services/{path}"), format!("[project]\nname = \"{name}\"\nversion = \"0.1.0\"\nrequires-python = \">=3.14\"\n{depends}{tail}").into_bytes()));
    files.into_iter().chain(manifests).collect()
}

fn solution(global: Option<&str>) -> BTreeMap<String, Vec<u8>> {
    let files = [
        ("Directory.Build.props", "<Project />\n"),
        (
            "apps/api/Api.csproj",
            concat!(
                "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework>",
                "<FixturePath>\n/repo/build/unrelated.targets\n</FixturePath></PropertyGroup>",
                "<ItemGroup><ProjectReference Include=\"../../libs/Shared/Shared.csproj\" /></ItemGroup></Project>\n"
            ),
        ),
        ("apps/api/Program.cs", "return;\n"),
        (
            "libs/Shared/Shared.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup><Import Project=\"../../build/common.targets\" /></Project>\n",
        ),
        (
            "libs/Other/Other.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup><Import Project=\"../../build/unrelated.targets\" /></Project>\n",
        ),
        ("build/common.targets", "<Project />\n"),
        ("build/unrelated.targets", "<Project />\n"),
        ("notes.txt", "Not read\n"),
    ];
    snapshot(iter::chain(files, global.map(|text| ("global.json", text))))
}

fn crates() -> BTreeMap<String, Vec<u8>> {
    const TILER: &str = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"tiler\"\nversion = \"0.1.0\"\n";
    snapshot([
        ("Cargo.toml", "[workspace]\nmembers = [\"apps/*\"]\nresolver = \"3\"\n"),
        ("Cargo.lock", TILER),
        ("apps/tiler/Cargo.toml", "[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        ("crates/legacy/Cargo.toml", "[package]\nname = \"legacy\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n"),
    ])
}

fn evaluation(image: &'static str, (path, text): (&'static str, &'static str), folder: &str, command: &[&str]) -> Evaluation<'static> {
    Evaluation { image, files: BTreeMap::from([(path, text.as_bytes())]), folder: folder.to_owned(), command: command.iter().map(|&word| word.to_owned()).collect() }
}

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

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::pnpm_links_through_dev_dependencies_and_leaves_dependents_out(
    node("./apps/portfolio"),
    stated(workspace(), &[("pnpm-workspace.yaml", PATCHED), (".npmrc", "auto-install-peers=true\n")]),
    ran,
    "",
    [
        set(&[".npmrc", "package.json", "patches/left-pad@1.3.0.patch", "pnpm-lock.yaml", "pnpm-workspace.yaml"]),
        set(&["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json"]),
        set(&["apps/portfolio", "packages/tokens", "packages/ui"]),
        set(&[]),
    ],
    None
)]
#[case::pnpm_workspace_below_the_repository_root(
    node("web/packages/ui"),
    workspace().into_iter().map(|(path, bytes)| (format!("web/{path}"), bytes)).collect(),
    ran,
    "web",
    [
        set(&["web/package.json", "web/pnpm-lock.yaml", "web/pnpm-workspace.yaml"]),
        set(&["web/apps/portfolio/package.json", "web/packages/tokens/package.json", "web/packages/ui/package.json", "web/packages/unrelated/package.json"]),
        set(&["web/packages/tokens", "web/packages/ui"]),
        set(&[]),
    ],
    None
)]
#[case::pnpm_file_folders_tarballs_and_injected_packages_before_the_install(
    node("./apps/web"),
    injected(),
    ran,
    "",
    [
        set(&["package.json", "packages/ui/package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "vendor/bar-1.0.0.tgz", "vendor/foo/package.json"]),
        set(&["apps/web/package.json", "packages/tokens/package.json", "packages/ui", "packages/unused/package.json", "vendor/foo"]),
        set(&["apps/web", "packages/tokens"]),
        set(&[]),
    ],
    None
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
    ran,
    "",
    [
        set(&["package.json", "packages/tokens/package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "schema.tgz"]),
        set(&["apps/portfolio/package.json", "packages/tokens", "packages/ui/package.json", "packages/unrelated/package.json"]),
        set(&["apps/portfolio", "packages/ui"]),
        set(&[]),
    ],
    None
)]
#[case::uv_workspace_below_the_repository_root_with_a_virtual_member(
    python("./services/apps/ingest"),
    stated(services(), &[("services/apps/ingest/.python-version", "3.15\n")]),
    uv,
    "services",
    [
        set(&["services/.python-version", "services/apps/ingest/.python-version", "services/pyproject.toml", "services/uv.lock"]),
        set(&["services/apps/ingest/pyproject.toml", "services/apps/web/pyproject.toml", "services/packages/lib/pyproject.toml", "services/packages/other/pyproject.toml"]),
        set(&["services/apps/ingest", "services/packages/lib"]),
        set(&[]),
    ],
    Some(("/repo/services", &[
        "services/.python-version",
        "services/apps/ingest/.python-version",
        "services/apps/ingest/pyproject.toml",
        "services/apps/web/pyproject.toml",
        "services/packages/lib/pyproject.toml",
        "services/packages/other/pyproject.toml",
        "services/pyproject.toml",
        "services/uv.lock",
    ][..]))
)]
#[case::dotnet_restore_graph_excludes_paths_in_property_values(
    project("./apps/api/Api.csproj"),
    solution(Some("{\n  // The SDK band used to capture the restore graph and imports.\n  \"sdk\": { \"version\": \"11.0.100\", \"rollForward\": \"latestFeature\" }\n}\n")),
    sdk,
    "",
    [set(&["Directory.Build.props", "build/common.targets", "global.json"]), set(&["apps/api/Api.csproj", "libs/Shared/Shared.csproj"]), set(&["apps/api", "libs/Shared"]), set(&[])],
    Some((
        "/repo",
        &["Directory.Build.props", "apps/api/Api.csproj", "build/common.targets", "build/unrelated.targets", "global.json", "libs/Other/Other.csproj", "libs/Shared/Shared.csproj"][..],
    ))
)]
fn closure_of_an_app_is_its_root_files_every_manifest_and_the_source_it_reaches(
    #[case] ecosystem: Ecosystem,
    #[case] snapshot: BTreeMap<String, Vec<u8>>,
    #[case] answer: fn(&[String]) -> Option<Vec<u8>>,
    #[case] root: &str,
    #[case] paths: [BTreeSet<String>; 4],
    #[case] container: Option<(&str, &[&str])>,
) -> Result<(), Read> {
    let (read, offered) = read(ecosystem, &snapshot, answer)?;
    let expected = (root.to_owned(), paths);
    assert_eq!((read.root.clone(), [read.files, read.manifests, read.sources, read.placeholders]), expected, "root, root files, manifests, sources, and stubs");
    let wanted = container.into_iter().map(|(workdir, held)| (workdir.to_owned(), set(held))).collect::<Vec<_>>();
    assert_eq!(offered, wanted, "native evaluation sees only restore inputs in one container lifecycle");
    Ok(())
}

#[test]
fn cargo_closure_is_what_cargo_resolves_and_its_paths_with_their_stubs_load_alone() -> Result<(), Box<dyn Error>> {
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
    let metadata = |folder: &TempDir, options: &[&str]| MetadataCommand::new().current_dir(folder.path()).other_options(options.iter().map(|&option| option.to_owned()).collect::<Vec<_>>()).exec();
    let written = |folder: &TempDir, files: Vec<(&str, &[u8])>| {
        files.into_iter().try_for_each(|(path, bytes)| {
            let file = folder.path().join(path);
            fs_err::create_dir_all(file.parent().unwrap_or_else(|| folder.path()))?;
            fs_err::write(&file, bytes)
        })
    };
    let whole = TempDir::new()?;
    written(&whole, fixture.iter().map(|(path, text)| (*path, text.as_bytes())).collect())?;
    let resolved = metadata(&whole, &[])?;
    let lockfile = ("Cargo.lock".to_owned(), fs_err::read(whole.path().join("Cargo.lock"))?);
    let snapshot = iter::chain(snapshot(fixture.iter().map(|(path, text)| (*path, text.as_str()))), [lockfile]).collect();
    let relative = |path: &cargo_metadata::camino::Utf8Path| path.strip_prefix(&resolved.workspace_root).map(|inner| inner.as_str().to_owned());
    let folder = |package: &cargo_metadata::Package| relative(package.manifest_path.parent().unwrap_or(&package.manifest_path));
    let answer = |command: &[String]| {
        let [_, _, _, _, specs @ ..] = command else { return None };
        let located = specs.iter().map(|spec| {
            let package = resolved.packages.iter().find(|package| *spec == format!("{}@{}", package.name, package.version))?;
            Some(format!("path+file:///repo/{}#{spec}\n", folder(package).ok()?))
        });
        located.collect::<Option<String>>().map(String::into_bytes)
    };
    let (read, offered) = read(crate_("./apps/tiler"), &snapshot, answer)?;
    let packages = resolved.packages.iter().map(|package| Ok((folder(package)?, package))).collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()?;
    let members = resolved.workspace_packages().into_iter().map(folder).collect::<Result<BTreeSet<_>, _>>()?;
    let mut next = vec!["apps/tiler".to_owned()];
    let mut reached = BTreeSet::new();
    iter::from_fn(|| {
        let at = next.pop()?;
        let paths = packages.get(&at).into_iter().flat_map(|package| package.dependencies.iter().filter_map(|dependency| dependency.path.as_deref().map(relative)));
        Some(paths.collect::<Result<Vec<_>, _>>().map(|paths| {
            next.extend(paths.into_iter().filter(|path| !reached.contains(path)));
            reached.insert(at);
        }))
    })
    .collect::<Result<(), _>>()?;
    let folders = read.manifests.iter().map(|listed| listed.trim_end_matches("/Cargo.toml").to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(read.sources, reached, "the sources are the path packages Cargo reaches from the app, through workspace, dev, and target tables");
    assert_eq!(folders, (&members | &reached).into_iter().filter(|member| !member.is_empty()).collect(), "the manifests are every member's but the root's");
    let evaluated = snapshot.keys().filter(|path| *path != "README.md").cloned().collect();
    assert_eq!(
        (&read.files, offered.as_slice()),
        (&set(&[".cargo/config.toml", "Cargo.lock", "Cargo.toml"]), &[("/repo".to_owned(), evaluated)][..]),
        "Cargo reads the manifests, its configuration and the names of the sources"
    );
    let part = TempDir::new()?;
    let kept = snapshot.iter().filter(|(path, _)| read.files.contains(*path) || read.manifests.contains(*path) || read.sources.iter().any(|source| path.starts_with(&format!("{source}/"))));
    written(&part, kept.map(|(path, bytes)| (path.as_str(), bytes.as_slice())).chain(read.placeholders.iter().map(|stub| (stub.as_str(), &b""[..]))).collect())?;
    let loaded = metadata(&part, &["--locked"])?;
    let cargo_targets = |graph: &cargo_metadata::Metadata| {
        let rooted = |path: &cargo_metadata::camino::Utf8Path| path.strip_prefix(&graph.workspace_root).map(cargo_metadata::camino::Utf8Path::to_path_buf);
        graph
            .workspace_packages()
            .into_iter()
            .map(|package| {
                let targets = package.targets.iter().map(|target| Ok((target.name.clone(), target.kind.clone(), rooted(&target.src_path)?))).collect::<Result<BTreeSet<_>, Box<dyn Error>>>()?;
                Ok((rooted(&package.manifest_path)?, targets))
            })
            .collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()
    };
    assert_eq!(cargo_targets(&loaded)?, cargo_targets(&resolved)?, "the reduced tree keeps every workspace member and its original target paths with the same lockfile");
    Ok(())
}

#[rstest]
#[case::pnpm_folder_no_importer_names(
    node("./apps/blog"),
    workspace(),
    ran,
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unlisted { folder, root } if folder == Path::new("apps/blog") && root.as_os_str().is_empty())
)]
#[case::pnpm_no_lockfile_at_or_above(
    node("./apps/portfolio"),
    without(workspace(), "pnpm-lock.yaml"),
    ran,
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unlocked { folder, lockfile: "pnpm-lock.yaml" } if folder == Path::new("apps/portfolio"))
)]
#[case::node_range_no_pin_admits(
    node("./apps/portfolio"),
    stated(workspace(), &[("apps/portfolio/package.json", r#"{ "name": "portfolio", "engines": { "node": ">=1000" } }"#)]),
    ran,
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unsatisfied { path, tool: "Node", range: _ } if path == Path::new("apps/portfolio/package.json"))
)]
#[case::pnpm_package_manager_with_no_exact_version(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "name": "studio", "packageManager": "pnpm@^12" }"#)]),
    ran,
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { path, field: "packageManager" } if path == Path::new("package.json"))
)]
#[case::dev_engines_name_another_manager(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "packageManager": "pnpm@12.23.0", "devEngines": { "packageManager": { "name": "npm", "version": "^11" } } }"#)]),
    ran,
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { path, field: "devEngines.packageManager" } if path == Path::new("package.json"))
)]
#[case::dev_engines_range_its_lockfile_records_no_version_of(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "^13" } } }"#)]),
    ran,
    |refused: &EcosystemError| matches!(
        refused,
        EcosystemError::Unsatisfied { path, tool: "pnpm", range } if path == Path::new("package.json") && Range::parse("^13").is_ok_and(|stated| **range == stated)
    )
)]
#[case::cargo_crate_its_lockfile_lists_not(
    crate_("./crates/legacy"),
    crates(),
    cargo,
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unlisted { folder, root } if folder == Path::new("crates/legacy") && root.as_os_str().is_empty())
)]
#[case::uv_folder_no_member_holds(
    python("./services/apps/blog"),
    services(),
    uv,
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unlisted { folder, root } if folder == Path::new("services/apps/blog") && root == Path::new("services"))
)]
fn closure_no_workspace_reads_is_refused_naming_its_cause(
    #[case] ecosystem: Ecosystem,
    #[case] snapshot: BTreeMap<String, Vec<u8>>,
    #[case] answer: fn(&[String]) -> Option<Vec<u8>>,
    #[case] refused: fn(&EcosystemError) -> bool,
) {
    let read = read(ecosystem, &snapshot, answer);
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
        read(node("./apps/portfolio"), &stated(workspace(), &[("apps/portfolio/package.json", &app), ("package.json", &root)]), ran).map(|(closure, _)| closure)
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
    let (read, _) = read(node("./apps/portfolio"), &stated(workspace(), &[("package.json", root)]), ran)?;
    assert_eq!(read.package_manager, Some(Version::from(want)), "{root}");
    Ok(())
}

#[test]
fn uv_project_its_export_installs_none_of_is_built_from_its_own_folder() -> Result<(), Read> {
    let (read, _) = read(python("./services/apps/web"), &services(), uv)?;
    assert_eq!((read.installed, read.sources), (false, set(&["services/apps/web", "services/packages/lib"])), "a virtual project's folder joins the sources uv's export names");
    Ok(())
}

#[rstest]
#[case::no_global_json(None, [11, 0, 1])]
#[case::patch_by_default_within_its_band(Some(r#"{ "sdk": { "version": "10.0.400" } }"#), [10, 0, 4])]
#[case::latest_feature_past_its_band(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "latestFeature" } }"#), [10, 0, 4])]
#[case::major_to_the_next_band_first(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "major" } }"#), [10, 0, 4])]
#[case::major_past_its_major(Some(r#"{ "sdk": { "version": "10.0.500", "rollForward": "major" } }"#), [11, 0, 1])]
fn dotnet_sdk_is_the_band_global_json_rolls_forward_to(#[case] global: Option<&str>, #[case] band: [u64; 3]) -> Result<(), Box<dyn Error>> {
    let (BuildInputs { images, .. }, _) = read(project("./apps/api/Api.csproj"), &solution(global), sdk)?;
    let reference: Reference = images.builder.reference.parse()?;
    let semver::Version { major, minor, patch, .. } = semver::Version::parse(reference.tag().ok_or("the SDK image's version")?)?;
    assert_eq!([major, minor, patch / 100], band, "the catalog pins SDK bands 10.0.4xx and 11.0.1xx, chosen by .NET's `rollForward` rules");
    Ok(())
}

#[rstest]
#[case::patch_with_no_pin_in_its_band(r#"{ "sdk": { "version": "10.0.100" } }"#, semver::Version::new(10, 0, 100), RollForward::Patch)]
#[case::disable_at_a_version_no_pin_holds(r#"{ "sdk": { "version": "10.0.403", "rollForward": "disable" } }"#, semver::Version::new(10, 0, 403), RollForward::Disable)]
#[case::latest_minor_above_every_pin(r#"{ "sdk": { "version": "11.1.100", "rollForward": "latestMinor" } }"#, semver::Version::new(11, 1, 100), RollForward::LatestMinor)]
fn dotnet_sdk_no_pin_satisfies_is_refused_with_its_version_and_roll(#[case] global: &str, #[case] stated: semver::Version, #[case] rolled: RollForward) {
    let read = read(project("./apps/api/Api.csproj"), &solution(Some(global)), sdk);
    assert_matches!(read, Err(Read::Ecosystem(EcosystemError::Unrolled { path, version, roll })) if path == Path::new("global.json") && version == stated && roll == rolled, "{global}");
}

#[rstest]
#[case::a_files_path(evaluation(UV, ("uv.lock", "version = 1\n"), "/repo/services", &["uv", "workspace", "list", "--paths"]))]
#[case::the_image(evaluation(DEBIAN, ("services/uv.lock", "version = 1\n"), "/repo/services", &["uv", "workspace", "list", "--paths"]))]
fn a_reading_is_kept_under_a_key_each_input_it_holds_changes(#[case] changed: Evaluation<'static>) {
    let listing = || evaluation(UV, ("services/uv.lock", "version = 1\n"), "/repo/services", &["uv", "workspace", "list", "--paths"]);
    let platform = Platform::default();
    let mut other = platform.clone();
    other.set_architecture(match platform.architecture() {
        Arch::ARM64 => Arch::Amd64,
        _ => Arch::ARM64,
    });
    let key = listing().key(&platform);
    assert_ne!(changed.key(&platform), key, "{changed:?} changes the evaluated inputs");
    assert_ne!(listing().key(&other), key, "evaluation on another builder architecture must not reuse this key");
}
