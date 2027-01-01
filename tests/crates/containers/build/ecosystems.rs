use core::assert_matches;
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
use zirbana_build::{
    Application, BaseImages, BuildError, Candidate, Content, Dockerfile, Ecosystem, EcosystemError, Evaluation, Inputs, PackageManager, Purpose, Reaction, Recipe, Variable, VariableName, WorkingTree,
};
use zirbana_registry::{PinnedImage, platforms};

use crate::shell;

// --- [TYPES] ---------------------------------------------------------------------------

type Files<'text> = &'text [(&'text str, &'text str)];
type Offered = [Version; 2];

#[derive(Debug, thiserror::Error)]
enum Read {
    #[error(transparent)]
    Ecosystem(#[from] EcosystemError),
    #[error("the reading asks {image}")]
    Asked { image: String, key: Digest },
}

// --- [VALUES] --------------------------------------------------------------------------

const APP: &str = "apps/portfolio/package.json";
const TOOLS: (&str, &str) = ("pnpm-lock.yaml", "importers: {.: {dependencies: {'@studio/ui': {specifier: 'workspace:*', version: 'link:packages/ui'}}}, apps/portfolio: {}, packages/ui: {}}");
const V9: (&str, &str) = ("pnpm-lock.yaml", include_str!("fixtures/node/pnpm-lock.yaml"));

const UV: Files<'_> = &[
    (
        "uv.lock",
        r#"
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
"#,
    ),
    ("requirements.txt", ""),
    (".python-version", "3.14"),
    ("apps/api/.python-version", "3.15"),
    ("apps/tools/.python-version", "3.13"),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn local(recipe: &Recipe) -> Vec<&str> {
    let folders = |path: &&String| ["web/apps/", "web/packages/", "web/vendor/"].iter().any(|folder| path.starts_with(folder));
    recipe.build.inputs.paths.iter().chain(&recipe.dependencies.inputs.paths).filter(folders).filter_map(|path| path.strip_prefix("web/")).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn tree(files: Files<'_>) -> BTreeMap<String, Vec<u8>> { files.iter().map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec())).collect() }

async fn wrote(folder: &Path, files: impl IntoIterator<Item = (impl AsRef<str>, impl AsRef<[u8]>)>) -> io::Result<()> {
    for (path, bytes) in files {
        let file = folder.join(path.as_ref());
        fs_err::tokio::create_dir_all(file.parent().unwrap_or(folder)).await?;
        fs_err::tokio::write(file, bytes).await?;
    }
    Ok(())
}

async fn recipe(application: &Application, purpose: Purpose, files: &BTreeMap<String, Vec<u8>>) -> Result<Recipe, Read> {
    let platform = platforms::new(Os::Linux, Arch::Amd64, None);
    application.recipe(purpose, files, async |evaluation: Evaluation<'_>| Err(Read::Asked { image: evaluation.image.reference.whole(), key: evaluation.key(&platform) })).await
}

async fn read(ecosystem: Ecosystem, files: &BTreeMap<String, Vec<u8>>) -> Result<Recipe, Read> { recipe(&Application { project: String::new(), ecosystem, .. }, Purpose::Release, files).await }

fn workspace(lock: (&str, &str), changed: Files<'_>) -> BTreeMap<String, Vec<u8>> {
    let root = r#"{ "devEngines": { "packageManager": [{ "name": "bun", "version": "1.5.0" }, { "name": "pnpm", "version": "12.23.0" }, { "name": "yarn", "version": "4.19.0" }] } }"#;
    let files = [
        lock,
        ("package.json", root),
        ("package.json.orig", "previous manifest"),
        (APP, r#"{ "name": "portfolio", "dependencies": { "@studio/ui": "1.0.0" } }"#),
        ("packages/tokens/package.json", r#"{ "name": "@studio/tokens" }"#),
        ("packages/ui/package.json", r#"{ "name": "@studio/ui", "devDependencies": { "@studio/tokens": "1.0.0" } }"#),
        ("packages/unrelated/package.json", r#"{ "name": "@studio/unrelated", "dependencies": { "@studio/ui": "1.0.0" } }"#),
        ("vendor/foo/package.json", r#"{ "name": "foo" }"#),
        ("patches/left-pad.patch", ""),
        ("pnpm-workspace.yaml", ""),
        ("tsconfig.base.json", ""),
        (".npmrc", ""),
        (".npmrc.local", "personal login"),
    ];
    files.iter().chain(changed).map(|(path, text)| (format!("web/{path}"), text.as_bytes().to_vec())).collect()
}

async fn node(folder: &str, lock: (&str, &str), changed: Files<'_>) -> Result<Recipe, Read> { read(Ecosystem::Node { folder: folder.into(), .. }, &workspace(lock, changed)).await }

fn python(folder: &str) -> Ecosystem { Ecosystem::Python { folder: folder.into() } }
fn rust(folder: &str) -> Ecosystem { Ecosystem::Rust { folder: folder.into(), binary: None } }
fn dotnet() -> Ecosystem { Ecosystem::Dotnet { project: "Api.csproj".into() } }

fn selecting(sdk: &str) -> BTreeMap<String, Vec<u8>> { tree(&[("Api.csproj", ""), ("global.json", &format!(r#"{{ "sdk": {{ {sdk} }} }} // .NET reads comments here"#))]) }

fn requested(version: &Version, patches: i64, roll: &str) -> String {
    let patch = version.patch().saturating_add_signed(patches);
    format!(r#""version": "{}.{}.{patch}", "rollForward": "{roll}""#, version.major(), version.minor())
}

async fn offered() -> Result<Offered, Box<dyn Error>> {
    match &read(dotnet(), &selecting(r#""version": "1.0.100", "rollForward": "disable""#)).await {
        Err(Read::Ecosystem(EcosystemError::Unsatisfied { offered, .. })) if let [oldest, .., newest] = offered.as_slice() => Ok([oldest.clone(), newest.clone()]),
        other => Err(format!("{other:?}").into()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DISCOVERY]

#[tokio::test]
async fn a_folder_offers_each_app_once_and_names_the_manifest_it_cannot_read() -> Result<(), Box<dyn Error>> {
    const LOCK: &str = "version = 4

[[package]]
name = \"tiler\"
version = \"0.1.0\"
";
    let files = [
        ("api/Dockerfile", "FROM scratch"),
        ("api/pyproject.toml", "[project]\nname = 'api'\n[project.scripts]\nserve = 'api:main'\n[build-system]\nrequires = ['setuptools']"),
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
    let home = TempDir::new()?;
    wrote(home.path(), files).await?;
    let working = WorkingTree::read(home.path(), None).await?;
    let found = async |selected: Option<&Path>| {
        let unread = |refused: EcosystemError| match refused {
            EcosystemError::Malformed { input, .. } => input,
            other => other.to_string(),
        };
        Ok::<_, Box<dyn Error>>(working.discover(selected).await?.into_iter().map(|(path, candidate)| (path, candidate.map_err(unread))).collect::<BTreeMap<_, _>>())
    };
    let app = |project: &str, ecosystem, entry| Candidate { content: Content::Application(Application { project: project.to_owned(), ecosystem, .. }), entry };
    let want = [
        ("api/Dockerfile", Ok(Candidate { content: Content::Dockerfile(Dockerfile { path: "api/Dockerfile".into(), .. }), entry: None })),
        ("broken/package.json", Err("broken/package.json".to_owned())),
        ("jobs/pyproject.toml", Ok(app("jobs", python("jobs"), Some(nev!["work".to_owned()])))),
        ("tiler/Cargo.toml", Ok(app("tiler", Ecosystem::Rust { folder: "tiler".into(), binary: Some("tiles".to_owned()) }, None))),
        ("web/package.json", Ok(app("web", Ecosystem::Node { folder: "web".into(), .. }, None))),
    ];
    assert_eq!(found(None).await?, want.map(|(path, candidate)| (PathBuf::from(path), candidate)).into());
    for manifest in ["api/pyproject.toml", "api/requirements.txt"] {
        let want = app("api", python("api"), Some(nev!["serve".to_owned()]));
        assert_eq!(found(Some(&Path::new(".").join(manifest))).await?, [(PathBuf::from(manifest), Ok(want))].into(), "beside a Dockerfile, by its own path");
    }
    Ok(())
}

// --- [NODE]

#[rstest]
#[case::pnpm_9_with_a_member_that_links_its_output(
    "pnpm@12.23.0",
    V9,
    r#""dependencies": { "@studio/ui": "workspace:*", "bar": "file:../../vendor/bar-1.0.0.tgz", "foo": "file:../../vendor/foo", "left-pad": "1.3.0" }"#,
    &["vendor/foo"]
)]
#[case::pnpm_13_with_an_injected_member_and_another_name(
    "pnpm@12.23.0",
    ("pnpm-lock.yaml", include_str!("fixtures/node/pnpm-lock.13.yaml")),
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
    let root = format!(r#"{{ "packageManager": "{manager}", "resolutions": {{ "pad": "file:./vendor/pad-1.0.0.tgz" }} }}"#);
    let app = |scripts: &str| format!(r#"{{ "name": "portfolio", {scripts} {dependencies} }}"#);
    let recipe = node("./web/apps/portfolio", lock, &[("package.json", &root), (APP, &app(r#""scripts": { "postinstall": "generate" },"#))]).await?;
    let Inputs { paths, texts, .. } = recipe.dependencies.inputs;
    let web = |paths: &[&[&str]]| paths.concat().into_iter().map(|path| format!("web/{path}")).collect::<BTreeSet<_>>();
    let settings: &[&str] = &[".npmrc", "pnpm-workspace.yaml", lock.0];
    let sources: &[&str] = &["package.json", "tsconfig.base.json", "apps/portfolio", "packages/tokens", "packages/ui"];
    let manifest_of = |folder: &&str| Path::new("web").join(folder).join("package.json").display().to_string();
    let manifests = ["", "apps/portfolio", "packages/tokens", "packages/ui", "packages/unrelated"].iter().chain(local).map(manifest_of).collect::<BTreeSet<_>>();
    assert_eq!(paths, web(&[settings, &["patches/left-pad.patch", "vendor/bar-1.0.0.tgz", "vendor/pad-1.0.0.tgz"]]), "settings and archives of the install");
    assert_eq!(texts.keys().cloned().collect::<BTreeSet<_>>(), manifests, "manifests of the install");
    assert_eq!(recipe.build.inputs.paths, web(&[settings, sources, local]), "linked source and the configuration beside it");
    let manifest = |bytes: &[u8]| serde_path_to_error::deserialize::<_, serde_json::Value>(&mut serde_json::Deserializer::from_slice(bytes));
    assert_eq!(manifest(texts.get("web/apps/portfolio/package.json").ok_or("the manifest of the app")?)?, manifest(app("").as_bytes())?);
    Ok(())
}

#[tokio::test]
async fn an_app_at_the_root_brings_each_file_of_its_own_and_no_sibling() -> Result<(), Read> {
    let recipe = node("web", V9, &[]).await?;
    let unprintable = Path::new(std::ffi::OsStr::from_bytes(b"web/media-\xff"));
    let sources = recipe.build.inputs.select(["web/server.js", "web/packages/ui/index.ts", "web/packages/unrelated/index.ts"].map(Path::new).into_iter().chain([unprintable]));
    let included = |path: &Path| sources.iter().any(|source| path.starts_with(source));
    assert!(included(Path::new("web/server.js")) && included(Path::new("web/packages/ui/index.ts")) && included(unprintable), "{sources:?}");
    assert!(!included(Path::new("web/packages/unrelated/index.ts")), "{sources:?}");
    Ok(())
}

#[rstest]
#[case::npm_with_a_namesake_from_a_registry_that_needs_an_archive(
    ("package-lock.json", r#"{"packages":{"":{},"apps/portfolio":{"dependencies":{"@studio/ui":"1.0.0"}},"packages/ui":{},
        "node_modules/@studio/ui":{"link":true,"resolved":"packages/ui"},"node_modules/pad":{"version":"1.0.0","resolved":"file:vendor/pad-1.0.0.tgz"},
        "apps/portfolio/node_modules/@studio/ui":{"version":"1.0.0","dependencies":{"pad":"^1.0.0"}}}}"#),
    &["vendor/pad-1.0.0.tgz"]
)]
#[case::bun_with_a_namesake_from_a_registry_that_needs_an_archive(
    ("bun.lock", r#"{"workspaces":{"":{"dependencies":{"@studio/ui":"1.0.0"}},"apps/portfolio":{"name":"portfolio","dependencies":{"@studio/ui":"1.0.0"}},"packages/ui":{"name":"@studio/ui"}},
        "packages":{"@studio/ui":["@studio/ui@1.0.0","",{"dependencies":{"pad":"^1.0.0"}}],"pad":["pad@./vendor/pad-1.0.0.tgz",{}],"portfolio":["portfolio@workspace:apps/portfolio"]}}"#),
    &["vendor/pad-1.0.0.tgz"]
)]
#[case::pnpm_with_a_catalog_that_names_a_namesake_of_a_member(
    ("pnpm-lock.yaml", r#"{"settings": {"catalogs": {"default": {"kit": {"specifier": "npm:foo@^1.0.0", "version": "1.0.0"}}}},
        "projects": {"apps/portfolio": {"dependencies": {"kit": "catalog:"}}, "packages/tokens": {"name": "foo"}, "packages/ui": {}},
        "packages": {"foo@1.0.0": {"dependencies": {"@studio/ui": "link:packages/ui"}}, "kit@1.0.0": {}}}"#),
    &["packages/ui"]
)]
#[case::pnpm_with_a_peer_that_the_root_alone_provides(
    ("pnpm-lock.yaml", r#"{"projects": {".": {"dependencies": {"theme": {"specifier": "workspace:*", "version": "link:packages/ui"}}},
        "apps/portfolio": {"dependencies": {"kit": {"specifier": "1.0.0", "with": {"theme": "link:packages/ui"}}}}, "packages/tokens": {}, "packages/ui": {}},
        "packages": {"kit@1.0.0": {"peerDependencies": {"theme": "*"}, "snapshots": [
            {"peerDependencies": {"theme": {"version": "link:packages/tokens"}}}, {"peerDependencies": {"theme": {"version": "link:packages/ui"}}}]}}}"#),
    &["packages/ui"]
)]
#[case::bun_where_the_root_takes_the_name_of_the_app(
    ("bun.lock", r#"{"workspaces":{"":{"dependencies":{"@studio/ui":"1.0.0","portfolio":"1.0.0"}},
        "apps/portfolio":{"name":"portfolio","dependencies":{"@studio/ui":"workspace:*"}},"packages/ui":{"name":"@studio/ui"}},
        "packages":{"@studio/ui":["@studio/ui@1.0.0","",{}],"portfolio":["portfolio@1.0.0","",{}],"./portfolio/@studio/ui":["@studio/ui@workspace:packages/ui"]}}"#),
    &["packages/ui"]
)]
#[case::pnpm_without_the_tools_of_the_root(TOOLS, &[])]
#[case::pnpm_with_the_tools_of_the_root(TOOLS, &["packages/ui"], true)]
#[tokio::test]
async fn a_node_app_gets_the_local_packages_its_lockfile_leads_to(#[case] lock: (&str, &str), #[case] want: &[&str], #[case(default)] include_workspace_root: bool) -> Result<(), Read> {
    let recipe = read(Ecosystem::Node { folder: "web/apps/portfolio".into(), include_workspace_root }, &workspace(lock, &[])).await?;
    assert_eq!(local(&recipe), [["apps/portfolio"].as_slice(), want].concat());
    Ok(())
}

#[rstest]
#[case::resolution_below_a_package("1.0.0", r#"{ "kit/pad": "file:./vendor/pad.tgz" }"#, &["vendor/pad.tgz"])]
#[case::resolution_below_another_package("1.0.0", r#"{ "tool/pad": "file:./vendor/pad.tgz" }"#, &[])]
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
"kit@workspace:packages/kit":
  resolution: "kit@workspace:packages/kit"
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
    let recipe = node("web/apps/portfolio", ("yarn.lock", lock), &[("package.json", &root), (".yarnrc.yml", &settings), (APP, app)]).await?;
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
    let built = [APP, "packages/tokens/package.json", "packages/ui/package.json"].map(|manifest| (manifest, r#"{ "scripts": { "build": "tsc" } }"#));
    let steps = format!("{:?}", node("web/apps/portfolio", ("pnpm-lock.yaml", lock), &built).await?.build);
    let places = ["/app/web/packages/tokens", "/app/web/packages/ui", "cd apps/portfolio"].map(|step| steps.find(step));
    assert!(places.iter().all(Option::is_some) && places.is_sorted() && !steps.contains("/app/web/packages/unrelated"), "{steps}");
    Ok(())
}

#[rstest]
#[case::folder_no_importer_names(&[], |refused: &EcosystemError| matches!(refused, EcosystemError::Unlisted { folder, .. } if folder == Path::new("web/apps/blog")), "web/apps/blog")]
#[case::no_lockfile_at_or_above(&[], |refused: &EcosystemError| matches!(refused, EcosystemError::Unlocked { folder, .. } if folder == Path::new("apps/portfolio")), "apps/portfolio")]
#[case::folder_outside_the_repository(
    &[("pnpm-lock.yaml", "importers: {apps/portfolio: {dependencies: {geo: {specifier: 'link:../../../../geo', version: 'link:../../../../geo'}}}}")],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Outside { path } if path.ends_with("geo"))
)]
#[case::lockfiles_of_two_package_managers(
    &[("yarn.lock", "")],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Contested { lockfiles, .. } if *lockfiles == ["pnpm-lock.yaml", "yarn.lock"])
)]
#[case::malformed_manifest_of_a_package_it_needs(
    &[("packages/tokens/package.json", "")],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Malformed { input, .. } if input == "web/packages/tokens/package.json")
)]
#[case::node_range_no_pin_admits(
    &[(APP, r#"{ "engines": { "node": ">=1000" } }"#)],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unsatisfied { path, offered, .. } if path == Path::new("web/apps/portfolio/package.json") && !offered.is_empty())
)]
#[case::package_manager_with_no_exact_version(
    &[("package.json", r#"{ "packageManager": "pnpm@^12" }"#)],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { manager: PackageManager::Pnpm, field: "packageManager", .. })
)]
#[case::dev_engines_name_another_manager(
    &[("package.json", r#"{ "packageManager": "pnpm@12.23.0", "devEngines": { "packageManager": { "name": "npm", "version": "11.4.2" } } }"#)],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { manager: PackageManager::Pnpm, field: "devEngines.packageManager", .. })
)]
#[case::dev_engines_range_the_lockfile_records_no_version_of(
    &[("package.json", r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "^13" } } }"#)],
    |refused: &EcosystemError| matches!(refused, EcosystemError::Unmanaged { manager: PackageManager::Pnpm, field: "devEngines.packageManager", .. })
)]
#[tokio::test]
async fn a_node_app_no_build_can_install_is_refused_naming_its_cause(#[case] changed: Files<'_>, #[case] is_cause: fn(&EcosystemError) -> bool, #[case(default("web/apps/portfolio"))] app: &str) {
    assert_matches!(node(app, V9, changed).await, Err(Read::Ecosystem(refused)) if is_cause(&refused));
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
    let toolchain = node("web/apps/portfolio", V9, &[("package.json", root), (APP, app)]).await?.toolchain;
    assert_eq!((toolchain.images.builder.reference.tag().and_then(|tag| tag.split('.').next()), toolchain.package_manager), (Some("24"), Some(Version::from(pnpm))), "{root}\n{app}");
    Ok(())
}

#[rstest]
#[case::without_a_lockfile("package.json", None)]
#[case::with_one("bun.lock", Some(PackageManager::Bun))]
fn a_folder_names_its_package_manager(#[case] file: &str, #[case] want: Option<PackageManager>) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    fs_err::write(folder.path().join(file), "")?;
    assert_eq!(PackageManager::of(folder.path())?, want);
    Ok(())
}

// --- [PYTHON]

#[rstest]
#[case::member_of_a_uv_workspace_beside_requirements_it_exported(UV, "apps/api", &[".python-version", "apps/api/.python-version", "uv.lock", "vendor/client.whl"])]
#[case::hashed_requirements(
    &[
        ("shop/requirements.txt", "-r requirements/base.txt\n./vendor/geo-1.0-py3-none-any.whl --hash=sha256:00\nredis==8.0 \\\n    --hash=sha256:00\n"),
        ("shop/requirements/base.txt", "--constraint=../constraints.txt\n-f wheels\n"),
        ("shop/constraints.txt", ""),
        ("shop/requirements/wheels/bar-1.0-py3-none-any.whl", ""),
        ("shop/vendor/geo-1.0-py3-none-any.whl", ""),
        ("shop/redis/__init__.py", ""),
    ],
    "shop",
    &["shop/constraints.txt", "shop/requirements.txt", "shop/requirements/base.txt", "shop/requirements/wheels", "shop/vendor/geo-1.0-py3-none-any.whl"]
)]
#[tokio::test]
async fn a_python_app_installs_from_the_files_its_lockfile_names_and_builds_from_its_folder(#[case] files: Files<'_>, #[case] folder: &str, #[case] installed: &[&str]) -> Result<(), Read> {
    let Recipe { dependencies, build, .. } = read(python(folder), &tree(files)).await?;
    let named = |paths: &[&str]| paths.iter().map(|path| (*path).to_owned()).collect::<BTreeSet<_>>();
    assert_eq!((dependencies.inputs.paths, build.inputs.paths), (named(installed), named(&[folder])));
    Ok(())
}

#[tokio::test]
async fn a_member_whose_wheel_is_outside_the_repository_is_refused_alone() {
    assert_matches!(read(python("apps/tools"), &tree(UV)).await, Err(Read::Ecosystem(EcosystemError::Outside { path })) if path == Path::new("../external/other.whl"));
}

#[rstest]
#[case::section_of_an_install("[install]\nindex-url = https://pypi.acme.dev/simple\n", "UV_INDEX_ACME_PASSWORD", Some("pip.conf"))]
#[case::other_spelling("[global]\nExtra_Index_Url: https://pypi.acme.dev/simple\n", "UV_INDEX_ACME_PASSWORD", Some("pip.conf"))]
#[case::secret_for_pip("[global]\ntimeout = 60\n", "PIP_INDEX_URL", Some("PIP_INDEX_URL"))]
#[case::comment_and_other_options("[global]\n# index-url = https://pypi.acme.dev/simple\ntimeout = 60\n", "UV_INDEX_ACME_PASSWORD", None)]
#[tokio::test]
async fn an_index_that_only_pip_reads_is_refused_by_the_name_of_its_setting(
    #[case] settings: &str,
    #[case] secret: VariableName,
    #[case] refused: Option<&str>,
    #[values(("pylock.toml", "packages = []"), ("requirements.txt", ""))] lock: (&str, &str),
) -> Result<(), Read> {
    let application = Application { project: "shop".to_owned(), ecosystem: python("shop"), variables: [(secret, Variable::Secret)].into(), .. };
    let setting = match recipe(&application, Purpose::Release, &tree(&[("pip.conf", settings), lock])).await {
        Ok(_) => None,
        Err(Read::Ecosystem(EcosystemError::PipSetting { setting })) => Some(setting),
        Err(other) => return Err(other),
    };
    assert_eq!(setting.as_deref(), refused, "{settings}");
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
    let Recipe { dependencies, build, .. } = read(python("shop"), &tree(&[("shop/pylock.toml", lock), ("shop/pyproject.toml", ""), ("geo/pyproject.toml", "")])).await?;
    let [installed, linked] =
        [(dependencies, "shop/pylock.third-party.toml"), (build, "shop/pylock.local.toml")].map(|(step, name)| step.inputs.texts.get(name).map(|text| String::from_utf8_lossy(text).into_owned()));
    let (installed, linked) = installed.zip(linked).ok_or("a lockfile for each step")?;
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
async fn a_build_of_its_own_starts_from_the_same_python_packages_in_a_release_and_under_up(#[case] lockfile: &str, #[case] lock: &str) -> Result<(), Read> {
    let files = tree(&[(lockfile, lock), ("pyproject.toml", "[project]\nname = 'shop'\n[build-system]\nrequires = ['hatchling']"), ("shop/__init__.py", "")]);
    let installed = async |purpose: Purpose, command: Option<NEVec<String>>| {
        let Recipe { dependencies, installation, .. } = recipe(&Application { project: "shop".to_owned(), ecosystem: python(""), command, .. }, purpose, &files).await?;
        Ok::<_, Read>((dependencies, installation))
    };
    let released = installed(Purpose::Release, Some(nev!["make".to_owned()])).await?;
    assert_eq!(installed(Purpose::Development(Reaction::Restart), Some(nev!["make".to_owned()])).await?, released);
    assert_ne!(installed(Purpose::Release, None).await?.1, released.1, "without a command, nothing uses them before they are packaged");
    Ok(())
}

// --- [RUST]

#[tokio::test]
async fn a_crate_is_built_from_what_cargo_links_and_its_files_load_alone_under_the_same_lockfile() -> Result<(), Box<dyn Error>> {
    let package = |name: &str, rest: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{rest}");
    let geo = r#"[dependencies]
common = { path = "../../../libs/common" }
[target.'cfg(unix)'.dev-dependencies]
testkit = { path = "../../tools/testkit" }
[build-dependencies]
codes = { path = "../../tools/codes" }
"#;
    let manifests = [
        ("libs/common/Cargo.toml", package("common", "[lib]\npath = \"common.rs\"\n[[bin]]\nname = \"inspect\"\n")),
        ("shop/.cargo/config.toml", "[build]\ntarget-dir = \"out\"\n".to_owned()),
        ("shop/Cargo.toml", package("site", "[workspace]\nmembers = [\"./apps/*\", \"crates/*\"]\nexclude = [\"crates/template\"]\n[workspace.dependencies]\ngeo = { path = \"crates/geo\" }\n")),
        ("shop/apps/tiler/Cargo.toml", package("tiler", "[dependencies]\ngeo.workspace = true\n[dev-dependencies]\ncodes = { path = \"../../tools/codes\" }\n")),
        ("shop/crates/geo/Cargo.toml", package("geo", geo)),
        ("shop/crates/other/Cargo.toml", package("other", "[lib]\npath = \"lib/other.rs\"\n[[test]]\nname = \"it\"\n[dependencies]\ngeo.workspace = true\n")),
        ("shop/crates/template/Cargo.toml", "[package]\nname = {{ name }}\n".to_owned()),
        ("shop/tools/codes/Cargo.toml", package("codes", "")),
        ("shop/tools/testkit/Cargo.toml", package("testkit", "")),
    ];
    let common = ["common.rs", "src/bin/inspect.rs"].map(|file| format!("libs/common/{file}"));
    let shop = [
        "bacon.toml",
        "src/lib.rs",
        "apps/tiler/src/main.rs",
        "crates/geo/src/lib.rs",
        "crates/other/lib/other.rs",
        "crates/other/asset.txt",
        "crates/other/src/bin/probe.rs",
        "crates/other/tests/it.rs",
        "tools/codes/src/lib.rs",
        "tools/testkit/src/lib.rs",
    ];
    let home = TempDir::new()?;
    let [whole, part] = ["whole", "part"].map(|name| home.path().join(name));
    wrote(&whole, manifests).await?;
    wrote(&whole, common.into_iter().chain(shop.map(|file| format!("shop/{file}"))).map(|file| (file, ""))).await?;
    let resolved = async |folder: &Path, options: &[&str]| {
        let printed = shell(&folder.join("shop"), r#"cargo metadata --format-version 1 "$@""#, options).await?;
        Ok::<_, io::Error>(printed.replace(&folder.display().to_string(), "/app"))
    };
    let want = resolved(&whole, &[]).await?;
    let working = WorkingTree::read(&whole, None).await?;
    let held = working.manifests().await?;

    let Recipe { dependencies, build, .. } = read(rust("./shop/apps/tiler"), held).await?;
    let folders = build.inputs.paths.iter().filter(|path| Path::new(path).extension().is_none()).collect::<Vec<_>>();
    assert_eq!(folders, ["libs/common", "shop/apps/tiler", "shop/crates/geo", "shop/tools/codes"], "through workspace and build tables, without what tests alone use");
    let (sources, Inputs { paths, texts, .. }) = (build.inputs.select(working.paths()), dependencies.inputs);
    let is_captured = |path: &String| paths.contains(path) || sources.iter().any(|source| Path::new(path).starts_with(source));
    wrote(&part, texts.iter().chain(held.iter().filter(|(path, _)| is_captured(path)))).await?;
    assert_eq!(resolved(&part, &["--locked"]).await?, want, "the reduced tree keeps its configuration, each member and its targets under the same lockfile");

    let root = read(rust("shop"), held).await?.build.inputs.select(working.paths());
    let included = |path: &str| root.iter().any(|source| Path::new(path).starts_with(source));
    assert!(included("shop/src/lib.rs") && !included("shop/crates/other/asset.txt"), "the root crate excludes a nested member it does not build");
    Ok(())
}

#[rstest]
#[case::in_the_workspace("tiler/Cargo.toml", "../vendor/pad")]
#[case::in_a_configuration_above_it(".cargo/config.toml", "vendor/pad")]
#[tokio::test]
async fn a_crate_that_a_patch_puts_below_a_registry_package_is_built_with_the_app(#[case] patching: &str, #[case] place: &str) -> Result<(), Read> {
    let lock = r#"version = 4
[[package]]
name = "kit"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = ["pad"]
[[package]]
name = "pad"
version = "1.2.0"
[[package]]
name = "tiler"
version = "0.1.0"
dependencies = ["kit"]
"#;
    let mut files = tree(&[
        ("tiler/Cargo.lock", lock),
        ("tiler/Cargo.toml", "[package]\nname = 'tiler'\nversion = '0.1.0'\n[dependencies]\nkit = '1'\n"),
        ("vendor/pad/Cargo.toml", "[package]\nname = 'pad'\nversion = '1.2.0'\n"),
    ]);
    let unpatched = read(rust("tiler"), &files).await;
    assert_matches!(unpatched, Err(Read::Ecosystem(EcosystemError::Malformed { input, .. })) if input == "tiler/Cargo.lock", "a local package that no manifest leads to");
    files.entry(patching.to_owned()).or_default().extend(format!("[patch.crates-io]\npad = {{ path = '{place}' }}\n").into_bytes());
    assert_eq!(read(rust("tiler"), &files).await?.build.inputs.paths, ["tiler", "vendor/pad"].map(str::to_owned).into());
    Ok(())
}

// --- [DOTNET]

#[rstest]
#[case::file_of_a_project("<Project/>", "Pages/Home.cs", false)]
#[case::lockfile_named_after_its_project("<Project/>", "packages.Api.lock.json", true)]
#[case::file_a_condition_names(r#"<Project><PropertyGroup Condition="Exists('local.txt')"/></Project>"#, "local.txt", true)]
#[case::file_a_pattern_finds_outside_the_project(r#"<Project><ItemGroup><Compile Include="../shared/**/*.cs"/></ItemGroup></Project>"#, "shared/Word.cs", true)]
#[tokio::test]
async fn a_new_file_asks_msbuild_again_only_where_it_can_change_the_answer(#[case] project: &str, #[case] added: &str, #[case] is_asked: bool) -> Result<(), String> {
    let key = async |added: Files<'_>| match read(dotnet(), &tree(&[[("Api.csproj", project)].as_slice(), added].concat())).await {
        Err(Read::Asked { key, .. }) => Ok(key),
        other => Err(format!("{other:?}")),
    };
    assert_eq!(key(&[(added, "")]).await? != key(&[]).await?, is_asked, "`{added}`");
    Ok(())
}

#[rstest]
#[case::no_version(|[_, newest]: &Offered| (String::new(), Some(newest.clone())))]
#[case::patch_by_default_within_its_band(|[oldest, _]: &Offered| (format!(r#""version": "{}.{}.{}""#, oldest.major(), oldest.minor(), oldest.patch() / 100 * 100), Some(oldest.clone())))]
#[case::patch_past_its_band(|[oldest, _]: &Offered| (requested(oldest, -100, "patch"), None))]
#[case::disable_at_a_version_no_image_holds(|[oldest, _]: &Offered| (requested(oldest, -1, "disable"), None))]
#[case::latest_feature_past_its_band(|[oldest, _]: &Offered| (requested(oldest, -100, "latestFeature"), Some(oldest.clone())))]
#[case::minor_never_past_its_major(|[oldest, _]: &Offered| (requested(oldest, 100, "minor"), None))]
#[case::major_to_the_nearest_band_first(|[oldest, _]: &Offered| (requested(oldest, -100, "major"), Some(oldest.clone())))]
#[case::major_past_its_major(|[oldest, newest]: &Offered| (requested(oldest, 100, "major"), Some(newest.clone())))]
#[tokio::test]
async fn dotnet_sdk_is_the_offered_release_global_json_rolls_forward_to(#[case] row: fn(&Offered) -> (String, Option<Version>)) -> Result<(), Box<dyn Error>> {
    let (sdk, want) = row(&offered().await?);
    let found = match read(dotnet(), &selecting(&sdk)).await {
        Err(Read::Asked { image, .. }) => Some(Version::parse(image.parse::<Reference>()?.tag().ok_or("the SDK image's version")?)?),
        Err(Read::Ecosystem(EcosystemError::Unsatisfied { .. })) => None,
        other => return Err(format!("{other:?}").into()),
    };
    assert_eq!(found, want, "{sdk}");
    Ok(())
}

#[rstest]
#[case::no_requirement(|[oldest, _]: &Offered| (String::new(), oldest.major(), oldest.major()))]
#[case::newest_major_allowed(|[oldest, _]: &Offered| (requested(oldest, -100, "latestMajor"), oldest.major(), oldest.major()))]
#[case::newer_sdk_required(|[oldest, newest]: &Offered| (requested(newest, 0, "patch"), oldest.major(), newest.major()))]
#[case::framework_without_an_sdk_of_its_own(|[oldest, newest]: &Offered| (String::new(), oldest.major() - 1, newest.major()))]
#[tokio::test]
async fn an_app_is_built_by_the_sdk_of_its_target_framework_where_global_json_allows_it(#[case] row: fn(&Offered) -> (String, u64, u64)) -> Result<(), Box<dyn Error>> {
    let (sdk, framework, want) = row(&offered().await?);
    let graph = serde_json::json!({
        "projects": ["Api.csproj"], "imports": [], "references": [], "extensions": ["obj"], "intermediates": ["obj/Debug"], "aot": false,
        "runtime": { "folder": "/usr/share/dotnet", "framework": framework, "supported": false },
    });
    let api = Application { project: String::new(), ecosystem: dotnet(), .. };
    let recipe = api.recipe(Purpose::Release, &selecting(&sdk), async |_: Evaluation<'_>| serde_json::to_vec(&graph).map_err(|failure| BuildError::Io(failure.into()))).await?;
    let major = |image: &PinnedImage| Version::parse(image.reference.tag()?).ok().map(|version| version.major());
    let BaseImages { builder, runtime } = &recipe.toolchain.images;
    assert_eq!([major(builder), major(runtime)], [Some(want); 2], "{sdk}");
    Ok(())
}

// --- [VARIABLES]

#[rstest]
#[case::nothing("", false)]
#[case::digit_first("1A", false)]
#[case::another_instruction("A\nRUN", false)]
#[case::platform_buildkit_sets("TARGETARCH", false)]
#[case::underscore_first("_A_1", true)]
fn a_variable_of_a_build_cannot_have_a_name_that_changes_the_dockerfile(#[case] name: &str, #[case] is_name: bool) {
    assert_eq!(name.parse::<VariableName>().is_ok(), is_name, "`{name}`");
}
