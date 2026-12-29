use core::assert_matches;
use core::num::NonZero;
use core::pin::pin;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Output;

use bollard::models::ContainerCreateBody;
use futures::future::{Either, select};
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_build::{Application, BuildError, Content, Ecosystem, Purpose, WorkingTree};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::images::Image;
use zirbana_docker::{ContainerSpec, DockerError, Label, Project};
use zirbana_docker_tests::{Object, own};
use zirbana_registry::platforms;

use super::{NAMESPACE, Outcome, application, built, captured, checkout, engine, evaluating, loaded, repository, run, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

const SITE: &str = "apps/![slug] $x/public";

const STALE_MODULES: &str = "import main, importlib.util, pathlib, struct, sys

def is_stale(path):
    source, compiled = pathlib.Path(path), pathlib.Path(importlib.util.cache_from_source(path))
    header = compiled.read_bytes()[4:16] if compiled.exists() else b''
    stated = struct.pack('<II', int(source.stat().st_mtime), source.stat().st_size)
    return header[4:] != (importlib.util.source_hash(source.read_bytes()) if any(header[:4]) else stated)

loaded = {getattr(module, '__file__', None) or '' for module in list(sys.modules.values())}
print(sorted(path for path in loaded if path.endswith('.py') and is_stale(path)))";

fn node(folder: &Path) -> (Ecosystem, &'static str) { (Ecosystem::Node { folder: folder.into(), .. }, "export default 37;\n") }

fn python(folder: &Path) -> (Ecosystem, &'static str) { (Ecosystem::Python { folder: folder.into() }, "proof = 37\n") }

fn rust(folder: &Path) -> (Ecosystem, &'static str) { (Ecosystem::Rust { folder: folder.into(), binary: None }, "pub const PROOF: u8 = 37;\n") }

fn dotnet(folder: &Path) -> (Ecosystem, &'static str) {
    (Ecosystem::Dotnet { project: folder.join("Api.csproj") }, "namespace Zirbana;\n\npublic static class Proof { public const int Value = 37; }\n")
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [APPLICATIONS]

#[rstest]
#[case::pnpm("node", node, "apps/portfolio", "packages/ui", "zirbana/resources.js", &["dist/server.js"], "ui 37\n")]
#[case::npm("npm", node, "apps/portfolio", "packages/ui", "zirbana/resources.js", &["dist/server.js"], "ui 37\n")]
#[case::yarn("yarn", node, "apps/portfolio", "packages/ui", "zirbana/resources.js", &["dist/server.js"], "ui 37\n")]
#[case::bun("bun", node, "apps/portfolio", "packages/ui", "zirbana/resources.js", &["bun", "dist/server.js"], "ui 37\n")]
#[case::node_outside_a_workspace("lone", node, "", "", "zirbana/resources.js", &["dist/server.js"], "lone 37 on 24\n")]
#[case::python("python", python, "services/apps/ingest", "services/packages/lib", "ingest/app_resources/__init__.py", &["ingest"], "lib 37\n")]
#[case::python_without_a_package_or_a_stale_module("python", python, "services/apps/web", "services/packages/lib", "app_resources.py", &["python", "-B", "-c", STALE_MODULES], "web lib 37\n[]\n")]
#[case::poetry("python", python, "poetry/shop", "geo", "shop/app_resources/__init__.py", &["shop"], "geo 37\n")]
#[case::pylock_with_a_local_folder("python", python, "pylock/shop", "geo", "shop/app_resources/__init__.py", &["shop"], "geo 37\n")]
#[case::hashed_requirements("python", python, "requirements/shop", "requirements/shop", "shop/app_resources/__init__.py", &["python", "-m", "shop"], "shop 37\n")]
#[case::rust("rust", rust, "apps/tiler", "crates/geo", "backend/mod.rs", &["tiler"], "geo 37\n")]
#[case::dotnet("dotnet", dotnet, "apps/api", "libs/Shared", "zirbana/Zirbana.g.cs", &["./Api"], "shared 37\n")]
#[tokio::test]
async fn an_app_is_built_from_its_own_closure_and_its_image_runs(
    #[case] fixture: &str,
    #[case] app: fn(&Path) -> (Ecosystem, &'static str),
    #[case] folder: &str,
    #[case] linked: &str,
    #[case] generated: &str,
    #[case] command: &[&str],
    #[case] printed: &str,
) -> Outcome<()> {
    let docker = engine()?;
    let (ecosystem, proof) = app(&Path::new(".").join(folder));
    let application = application(ecosystem);
    let inputs =
        application.inputs(Purpose::Release, WorkingTree::read(&checkout(fixture), None).await?.manifests().await?, evaluating(&docker, &docker.daemon().await?.platform, BTreeMap::new())?).await?;
    assert_eq!(inputs.sources, [folder, linked].map(str::to_owned).into(), "the app and what it depends on");
    let generated = Path::new(folder).join(generated).display().to_string();
    let image = Box::pin(built(&docker, fixture, Content::Application(application), &[(&generated, proof)])).await?;
    let Output { status, stdout, stderr } = run(&image, command)?;
    assert_eq!((status.code(), String::from_utf8_lossy(&stdout).as_ref(), String::from_utf8_lossy(&stderr).as_ref()), (Some(0), printed, ""));
    Ok(())
}

#[rstest]
#[case::python(
    "python",
    Ecosystem::Python { folder: "./services/apps/web".into() },
    ("services/apps/web/app_resources.py", "proof = 37\n"),
    &["python", "-c", "import ssl; ssl.create_default_context().get_ca_certs()[0]"]
)]
#[case::rust(
    "rust",
    Ecosystem::Rust { folder: "./apps/tiler".into(), binary: None },
    ("apps/tiler/backend/mod.rs", "pub const PROOF: u8 = 37;\n"),
    &["test", "-s", "/etc/ssl/certs/ca-certificates.crt"]
)]
#[tokio::test]
async fn an_app_trusts_the_authorities_of_public_servers(#[case] case: &str, #[case] ecosystem: Ecosystem, #[case] generated: (&str, &str), #[case] command: &[&str]) -> Outcome<()> {
    let docker = engine()?;
    let image = Box::pin(built(&docker, case, Content::Application(application(ecosystem)), &[generated])).await?;
    let Output { status, stderr, .. } = run(&image, command)?;
    assert_eq!((status.code(), String::from_utf8_lossy(&stderr).as_ref()), (Some(0), ""));
    Ok(())
}

#[tokio::test]
async fn msbuild_captures_published_archives_and_packages_from_enabled_project_feeds() -> Outcome<()> {
    let docker = engine()?;
    let project = br#"<Project Sdk="Microsoft.NET.Sdk">
        <PropertyGroup>
            <TargetFramework>net10.0</TargetFramework>
            <RestoreConfigFile>settings/feeds.config</RestoreConfigFile>
        </PropertyGroup>
        <Import Project="settings/build.xml" Condition="Exists('settings/build.xml')"/>
        <ItemGroup>
            <ProjectReference Include="libs/Shared.csproj;tools/Tool.csproj"/>
            <Content Include="assets/Example.nupkg" CopyToPublishDirectory="PreserveNewest"/>
            <Content Remove="assets/tools/Old.nupkg"/>
        </ItemGroup>
    </Project>"#;
    let imported = br#"<Project>
        <PropertyGroup Condition="'$(SelfContained)' == 'true' And '$(Configuration)' == 'Release'">
            <RestoreAdditionalProjectSources>runtime-feed</RestoreAdditionalProjectSources>
        </PropertyGroup>
        <ItemGroup>
            <Content Include="assets/tools/**/*" Exclude="assets/tools/private/**"/>
            <None Update="assets/templates/*.nupkg" CopyToOutputDirectory="Always"/>
        </ItemGroup>
    </Project>"#;
    let explicit = br#"<configuration><packageSources><clear/><add key="app" value="../app-feed"/></packageSources></configuration>"#;
    let config = br#"<configuration>
        <packageSources>
            <clear/>
            <add key="local" value="../vendor packages"/>
            <add key="old" value="../retired"/>
        </packageSources>
        <disabledPackageSources><add key="old" value="true"/></disabledPackageSources>
    </configuration>"#;
    let mapped = br#"<configuration>
        <packageSources>
            <clear/>
            <add key="tools" value="../assets/tools"/>
            <add key="other" value="../other"/>
        </packageSources>
        <packageSourceMapping><packageSource key="other"><package pattern="*"/></packageSource></packageSourceMapping>
    </configuration>"#;
    let projects = [("Api.csproj", project.as_slice()), ("libs/Shared.csproj", b"<Project/>".as_slice()), ("tools/Tool.csproj", b"<Project/>".as_slice())];
    let settings = [("settings/feeds.config", explicit.as_slice()), ("settings/build.xml", imported.as_slice()), ("libs/NuGet.Config", config.as_slice()), ("tools/NuGet.Config", mapped.as_slice())];
    let selected =
        ["app-feed/Api.1.0.0.nupkg", "runtime-feed/Host.1.0.0.nupkg", "vendor packages/Support.1.0.0.nupkg", "assets/Example.nupkg", "assets/tools/Tool.nupkg", "assets/templates/Kit.nupkg"];
    let excluded = ["retired/Support.0.9.0.nupkg", "assets/tools/private/Tool.nupkg", "assets/tools/Old.nupkg", "assets/Unused.nupkg"];
    let packages = selected.into_iter().chain(excluded);
    let checkout = tempfile::tempdir()?;
    projects.into_iter().chain(settings).chain(packages.clone().map(|path| (path, b"".as_slice()))).try_for_each(|(path, bytes)| {
        let file = checkout.path().join(path);
        fs_err::create_dir_all(file.parent().unwrap_or(checkout.path()))?;
        fs_err::write(file, bytes)
    })?;
    let tree = WorkingTree::read(checkout.path(), None).await?;
    let app = application(Ecosystem::Dotnet { project: "Api.csproj".into() });
    let inputs = app.inputs(Purpose::Release, tree.manifests().await?, evaluating(&docker, &docker.daemon().await?.platform, BTreeMap::new())?).await?;
    let sources = inputs.source_paths(tree.paths());
    let captured = packages.filter(|&path| inputs.dependencies.paths.contains(path) || sources.iter().any(|at| Path::new(path).starts_with(at)));
    let configs = settings.map(|(path, _)| path);
    assert_eq!(configs.into_iter().filter(|&path| inputs.dependencies.paths.contains(path)).collect::<Vec<_>>(), configs);
    assert_eq!(captured.collect::<Vec<_>>(), selected);
    Ok(())
}

#[tokio::test]
async fn a_failed_msbuild_import_reports_the_error_without_the_password_from_nuget_credentials() -> Outcome<()> {
    let (docker, password) = (engine()?, unique("password"));
    let name = "NuGetPackageSourceCredentials_local";
    let credentials = [(name.to_owned(), format!("Username=build;Password={password}").into_bytes().into())].into();
    let feed = unique("feed");
    let project = format!(
        r#"<Project>
        <Import Condition="'$({name})' != ''" Project="{feed}/$([System.Text.RegularExpressions.Regex]::Replace('$({name})', '^.*Password=', '')).props"/>
    </Project>"#
    );
    let app = Application { secrets: [name.parse()?].into(), ..application(Ecosystem::Dotnet { project: "Api.csproj".into() }) };
    let files = BTreeMap::from([("Api.csproj".to_owned(), project.into_bytes())]);
    let result = app.inputs(Purpose::Release, &files, evaluating(&docker, &docker.daemon().await?.platform, credentials)?).await;
    assert_matches!(result, Err(BuildError::Docker(DockerError::Exited { source, .. })) if source.diagnostic.contains(&feed) && !source.diagnostic.contains(&password));
    Ok(())
}

// --- [STATIC_FILES]

#[tokio::test]
async fn a_folder_is_served_with_each_byte_mode_and_link_and_nothing_beside_it() -> Outcome<()> {
    let (docker, project) = (engine()?, Project::new(NAMESPACE, unique("files")));
    own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
    let content = Content::Files { folder: SITE.into(), from: None };
    let image = Box::pin(built(&docker, "files", content, &[])).await?;
    let probe = Probe { check: Some(Check::Http { port: const { NonZero::new(80).unwrap() }, path: "/index.html".to_owned() }), .. };
    let body = ContainerCreateBody { env: Some(vec!["SERVER_ROOT=/public".to_owned()]), ..ContainerCreateBody::default() };
    let spec = ContainerSpec { identity: "files".to_owned(), name: project.container_name("files"), project, image, body, probe, .. };
    let id = docker.converge(&spec).await.map_err(|failures| format!("{failures:?}"))?;
    let words = fs_err::read(checkout("files").join(SITE).join("words.bin"))?;
    assert_eq!(docker.read_file(&NAMESPACE, &id, "/public/words.bin", Limits { .. }).await?.as_deref(), Some(words.as_slice()), "a file longer than one chunk of the transfer");
    let mode = async |path: &str| docker.file_status(&id, path).await.map(|held| held.map(|held| (held.file_mode & 0o777, held.link_target.is_empty())));
    assert_eq!((mode("/public/index.html").await?, mode("/public/words.bin").await?), (Some((0o644, true)), Some((0o755, true))));
    assert_eq!((mode("/public/home.html").await?.map(|(_, plain)| plain), mode("/public/notes.txt").await?), (Some(false), None));
    Ok(())
}

#[tokio::test]
async fn a_folder_of_thousands_of_small_files_is_built() -> Outcome<()> {
    let (docker, run) = (engine()?, unique("page"));
    let pages = (0..8_000).map(|page| (format!("{SITE}/pages/{page}.html"), format!("{run} {page}"))).collect::<Vec<_>>();
    let pages = pages.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect::<Vec<_>>();
    let image = Box::pin(built(&docker, "files", Content::Files { folder: SITE.into(), from: None }, &pages)).await?;
    assert!(docker.acquire(&image, None).await?.has_digest(&image.digest));
    Ok(())
}

// --- [BUILDS]

#[tokio::test]
async fn a_failed_build_returns_what_its_command_said_and_one_no_engine_can_run_is_refused_before_it_starts() -> Outcome<()> {
    let (docker, script) = (engine()?, "printf 'fixture refused the build\\n' >&2; exit 17");
    let application = Application { command: Some(nev!["sh".to_owned(), "-c".to_owned(), script.to_owned()]), ..application(Ecosystem::Node { folder: "./".into(), .. }) };
    let repository = repository()?;
    let capture = captured(&docker, "lone", Content::Application(application), &[], repository.repository()).await?;
    let failed = loaded(&docker, &capture, &repository).await;
    assert_matches!(
        failed.as_ref().map_err(NEVec::first),
        Err(BuildError::Command { code: 17, output, .. }) if output.as_ref() == "fixture refused the build"
    );
    assert_eq!(docker.image(&capture.definition().published_in(&repository).whole(), None).await?, None);
    let windows = capture.on(nev![platforms::parse("windows/amd64").ok_or("a platform")?]);
    assert_matches!(loaded(&docker, &windows, &repository).await.as_ref().map_err(NEVec::first), Err(BuildError::Unoffered { .. }));
    Ok(())
}

#[tokio::test]
async fn a_build_ends_with_its_image_while_another_home_removes_images_without_a_name() -> Outcome<()> {
    let (docker, bound, key) = (engine()?, const { NonZero::new(4).unwrap() }, NAMESPACE.key("build"));
    for _ in 0..4 {
        let repository = repository()?;
        let capture = captured(&docker, "files", Content::Files { folder: SITE.into(), from: None }, &[], repository.repository()).await?;
        let is_needed = |held: &Image, _: &str| held.label(&key) != Some(repository.repository()) || !held.names.is_empty();
        let pruning = pin!(async {
            loop {
                if let Err(failures) = docker.prune_images(None, is_needed, bound).await {
                    break failures;
                }
            }
        });
        let image = match select(pin!(loaded(&docker, &capture, &repository)), pruning).await {
            Either::Left((image, _)) => image.map_err(|failures| format!("{failures:?}"))?,
            Either::Right((failures, _)) => return Err(format!("{failures:?}").into()),
        };
        assert!(docker.image(&image.reference.whole(), None).await?.is_some_and(|held| held.has_digest(&image.digest)), "{image}");
    }
    Ok(())
}
