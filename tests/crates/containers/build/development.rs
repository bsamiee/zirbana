use core::assert_matches;
use core::error::Error;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{self, Read};
use std::path::Path;
use std::sync::nonpoison::Mutex;

use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, Os};
use rstest::rstest;
use tempfile::TempDir;
use tokio::task::yield_now;
use zirbana_build::{
    Application, Archives, Build, BuildError, Capture, Content, Development, DevelopmentStage, Dockerfile, Ecosystem, EcosystemError, Evaluation, Evaluator, Image, LockedRevision, Reaction,
    WorkingTree,
};
use zirbana_docker::{Docker, Host, Namespace};
use zirbana_filesystem::Cache;
use zirbana_registry::{Client, platforms};

use crate::{shell, unasked};

// --- [VALUES] --------------------------------------------------------------------------

const SOURCE: &str = r#"echo '{"packageManager":"pnpm@12.23.0"}' > package.json
echo "{lockfileVersion: '9.0', importers: {.: {}}}" > pnpm-lock.yaml
echo 'serve()' > server.js"#;

const FOLDERS: &str = "mkdir -p cmd assets docs/legal
echo 'FROM scratch' > Dockerfile; echo '*.log' > .dockerignore
for file in go.mod go.sum cmd/main.go assets/logo.svg docs/draft.md docs/legal/text.md; do echo one > $file; done";

const PYTHON: &str = r#"mkdir -p schemas src/shop
echo one > schemas/order.sql
echo > hatch_build.py
echo 'def main(): ...' > src/shop/main.py
echo '[project]
name = "shop"
version = "0.1.0"
[project.scripts]
shop = "shop.main:main"
[build-system]
requires = ["hatchling"]
[tool.uv]
cache-keys = [{ file = "messages/*.proto" }, { file = "src/shop/version.py" }]' > pyproject.toml
echo 'package = [{ name = "shop", source = { editable = "." } }]' > uv.lock"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn packed(development: &Development, archives: &Path) -> Result<LockedRevision, BuildError> {
    development.revision(&Archives::new(archives.to_owned()), &Build { builders: &[], registry: &Client::default(), .. }).await
}

async fn archived(development: &Development, archives: &Path) -> Result<BTreeMap<String, (String, u64)>, BuildError> {
    let locked = packed(development, archives).await?;
    let mut files = tar::Archive::new(fs_err::File::open(&locked.revision.archive)?);
    let read = |entry: io::Result<tar::Entry<'_, _>>| {
        let mut entry = entry?;
        let (path, time, mut text) = (entry.path()?.display().to_string(), entry.header().mtime()?, String::new());
        entry.read_to_string(&mut text)?;
        Ok((path, (text, time)))
    };
    Ok(files.entries()?.map(read).collect::<io::Result<_>>()?)
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn followed(folder: &Path, content: Content, reaction: Reaction, read: &[&str]) -> Result<Development, BuildError> {
    let platform = platforms::new(Os::Linux, Arch::Amd64, None);
    let paths = async |_: &Capture| Ok(read.iter().map(|&path| path.to_owned()).collect());
    WorkingTree::read(folder, None).await?.develop(&Image { content, .. }, &platform, reaction, unasked, paths).await
}

fn synchronized(path: &str, sync: &[(&str, &str)]) -> Content {
    let sync = sync.iter().map(|&(source, place)| (source.into(), place.to_owned())).collect();
    Content::Dockerfile(Dockerfile { path: path.into(), develop: Some(DevelopmentStage { sync, .. }), .. })
}

async fn developed(folder: &Path, reaction: Reaction) -> Result<Development, BuildError> {
    let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, .. };
    followed(folder, Content::Application(application), reaction, &[]).await
}

async fn installed(folder: &Path, command: Option<&NEVec<String>>) -> Result<[Digest; 3], Box<dyn Error>> {
    let (ecosystem, inputs) = (Ecosystem::Python { folder: ".".into() }, Some(["schemas".into()].into()));
    let application = Application { project: "shop".to_owned(), ecosystem, command: command.cloned(), inputs, .. };
    let development = followed(folder, Content::Application(application), Reaction::Restart, &[]).await?;
    let installation = development.archives().nth(1).cloned().ok_or("an archive of the installation")?;
    Ok([development.image().digest(), installation, development.digest().clone()])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::source("echo 'other()' > server.js", false)]
#[case::script(r#"echo '{"packageManager":"pnpm@12.23.0","scripts":{"start":"node server.js"}}' > package.json"#, false)]
#[case::compiler_options("echo '{}' > tsconfig.json", false)]
#[case::dependency(r#"echo '{"packageManager":"pnpm@12.23.0","dependencies":{"left-pad":"1.3.0"}}' > package.json"#, true)]
#[case::package_manager_setting("echo 'engine-strict=true' > .npmrc", true)]
#[tokio::test]
async fn an_edit_needs_another_image_only_where_an_install_reads_it(#[case] edit: &str, #[case] installs: bool) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), SOURCE, &[]).await?;
    let before = developed(home.path(), Reaction::Restart).await?;
    shell(home.path(), edit, &[]).await?;
    let after = developed(home.path(), Reaction::Restart).await?;
    assert_ne!(after.digest(), before.digest(), "`{edit}` is a revision of its own");
    assert_eq!(after.image().digest() != before.image().digest(), installs, "`{edit}`");
    Ok(())
}

#[rstest]
#[case::source("echo 'other' > Program.cs", 1)]
#[case::project("echo '<Project />' > Api.csproj", 2)]
#[case::new_file("echo 'new' > Order.cs", 2)]
#[tokio::test]
async fn a_project_is_evaluated_again_once_a_manifest_or_the_list_of_its_files_changed(#[case] edit: &str, #[case] evaluations: usize) -> Result<(), Box<dyn Error>> {
    const GRAPH: &str =
        r#"{"projects":["Api.csproj"],"imports":[],"references":[],"extensions":[],"intermediates":[],"aot":false,"runtime":{"folder":"/usr/share/dotnet","framework":11,"supported":true}}"#;
    let (home, asked) = (TempDir::new()?, AtomicUsize::new(0));
    shell(home.path(), "echo '<Project Sdk=\"Microsoft.NET.Sdk.Web\" />' > Api.csproj; echo 'first' > Program.cs", &[]).await?;
    let (platform, ecosystem) = (platforms::new(Os::Linux, Arch::Amd64, None), Ecosystem::Dotnet { project: "Api.csproj".into() });
    let image = Image { content: Content::Application(Application { project: "shop".to_owned(), ecosystem, .. }), .. };
    let run = async |_: Evaluation<'_>| {
        asked.fetch_add(1, Ordering::Relaxed);
        Ok::<_, BuildError>(GRAPH.as_bytes().to_vec())
    };
    let develop = async |working: &WorkingTree| working.develop(&image, &platform, Reaction::Restart, &run, async |_: &Capture| Ok(BTreeSet::new())).await;
    let earlier = WorkingTree::read(home.path(), None).await?;
    let before = develop(&earlier).await?;
    shell(home.path(), edit, &[]).await?;
    let after = develop(&WorkingTree::read(home.path(), Some(&earlier)).await?).await?;
    assert_eq!(asked.load(Ordering::Relaxed), evaluations, "after `{edit}`");
    assert_ne!(after.digest(), before.digest(), "`{edit}` is a revision of its own");
    Ok(())
}

#[tokio::test]
async fn compiled_files_have_an_archive_for_each_platform_beside_one_image() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), PYTHON, &[]).await?;
    let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Python { folder: ".".into() }, .. };
    let (working, image) = (WorkingTree::read(home.path(), None).await?, Image { content: Content::Application(application), .. });
    let on = async |architecture| {
        let platform = platforms::new(Os::Linux, architecture, None);
        working.develop(&image, &platform, Reaction::Restart, unasked, async |_: &Capture| Ok(BTreeSet::new())).await
    };
    let (one, other) = (on(Arch::Amd64).await?, on(Arch::ARM64).await?);
    assert_eq!(one.image().digest(), other.image().digest());
    assert_eq!((one.archives().count(), one.archives().chain(other.archives()).collect::<HashSet<_>>().len()), (2, 4), "revision and installation of both");
    Ok(())
}

#[tokio::test]
async fn an_image_is_free_once_the_last_session_that_holds_it_has_ended() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let [one, other] = [(); 2].map(|()| Archives::new(folder.path().to_owned()));
    let image = "zirbana/shop/web:0f1e-linux-amd64".parse::<Reference>()?;
    let building = Mutex::new(Vec::new());
    let build = async |name: &'static str| {
        building.lock().push(name);
        yield_now().await;
        building.lock().push(name);
        Ok::<_, io::Error>(())
    };
    let (first, last) = tokio::join!(one.hold_image(&image, async || build("one").await), other.hold_image(&image, async || build("other").await));
    let (((), first), ((), last)) = (first?, last?);
    let order = building.into_inner();
    assert!(order.as_chunks::<2>().0.iter().all(|[began, ended]| began == ended), "two sessions build one image after the other: {order:?}");
    drop(first);
    assert_matches!(one.release_image(&image)?, None, "the other session holds it");
    one.retain([]).await?;
    assert_matches!(one.release_image(&image)?, None, "a cleanup leaves the lock of the other session");
    drop(last);
    assert_matches!(one.release_image(&image)?, Some(_));
    one.retain([]).await?;
    assert_eq!(fs_err::read_dir(folder.path())?.count(), 0, "a cleanup leaves no file of an image that is free");
    Ok(())
}

#[rstest]
#[case::module("echo 'def main(): serve()' > src/shop/main.py", [false, false])]
#[case::module_beside_it("echo > src/shop/routes.py", [false, false])]
#[case::package_beside_it("mkdir src/billing; echo > src/billing/__init__.py", [false, true])]
#[case::script("sed -i 's/shop.main:main/shop.main:run/' pyproject.toml", [false, true])]
#[case::compiled_module("echo 'int answer;' > src/shop/_core.c", [false, true])]
#[case::build_hook("echo 'import hatchling' > hatch_build.py", [false, true])]
#[case::template("echo > src/shop/page.html", [false, false])]
#[case::file_the_project_names("mkdir messages; echo > messages/order.proto", [false, true])]
#[case::module_the_project_names("echo '__version__ = \"2\"' > src/shop/version.py", [false, true])]
#[case::linter_setting("echo '[tool.ruff]' >> pyproject.toml", [false, true])]
#[case::dependency("sed -i '/^version/a dependencies = [\"iniconfig\"]' pyproject.toml", [true, true])]
#[tokio::test]
async fn a_python_package_is_installed_again_only_after_an_edit_its_editable_install_reads(
    #[case] edit: &str,
    #[case] changed: [bool; 2],
    #[values(None, Some(nev!["make".to_owned()]))] command: Option<NEVec<String>>,
) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), PYTHON, &[]).await?;
    let [image, installation, revision] = installed(home.path(), command.as_ref()).await?;
    shell(home.path(), edit, &[]).await?;
    let [edited_image, edited_installation, edited] = installed(home.path(), command.as_ref()).await?;
    assert_eq!([edited_image != image, edited_installation != installation], changed, "image and installation after `{edit}`");
    assert_ne!(edited, revision, "`{edit}` is a revision of its own");
    Ok(())
}

#[rstest]
#[case::the_installation(None, true)]
#[case::a_build_of_its_own(Some(nev!["make".to_owned()]), false)]
#[tokio::test]
async fn a_file_the_application_names_beside_a_python_package_belongs_to_what_builds_it(#[case] command: Option<NEVec<String>>, #[case] installs: bool) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), PYTHON, &[]).await?;
    let [_, installation, revision] = installed(home.path(), command.as_ref()).await?;
    shell(home.path(), "echo two > schemas/order.sql", &[]).await?;
    let [_, edited_installation, edited] = installed(home.path(), command.as_ref()).await?;
    assert_eq!((edited_installation != installation, edited != revision), (installs, true));
    Ok(())
}

#[tokio::test]
async fn a_project_with_nothing_to_run_is_packed_without_a_builder_and_dates_files_by_their_content() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), SOURCE, &[]).await?;
    let first = archived(&developed(home.path(), Reaction::Restart).await?, archives.path()).await?;
    shell(home.path(), "echo 'edited()' > server.js", &[]).await?;
    let second = archived(&developed(home.path(), Reaction::Restart).await?, archives.path()).await?;
    let [before, after] = [&first, &second].map(|files| files.get("app/server.js"));
    assert_eq!([before, after].map(|file| file.map(|(text, _)| text.as_str())), [Some("serve()\n"), Some("edited()\n")]);
    assert_ne!(before.map(|(_, time)| time), after.map(|(_, time)| time), "a program that compares times sees the edit");
    assert_eq!(first.get("app/pnpm-lock.yaml"), second.get("app/pnpm-lock.yaml"));
    Ok(())
}

#[tokio::test]
async fn an_archive_stays_while_a_revision_holds_it_or_somebody_needs_it() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), SOURCE, &[]).await?;
    let first = developed(home.path(), Reaction::Restart).await?;
    shell(home.path(), "echo 'edited()' > server.js", &[]).await?;
    let second = developed(home.path(), Reaction::Restart).await?;
    let retained = async |needed: &[&Digest]| {
        Archives::new(archives.path().to_owned()).retain(needed.iter().copied()).await?;
        Ok::<_, io::Error>(fs_err::read_dir(archives.path())?.count())
    };
    let written_twice = async |development: &Development| tokio::join!(packed(development, archives.path()), packed(development, archives.path()));
    let ((early, late), (earlier, later)) = (written_twice(&first).await, written_twice(&second).await);
    drop((early?, later?));
    let held = (late?, earlier?);
    fs_err::write(archives.path().join(".cut.tar"), "what a killed writer left")?;
    assert_eq!(retained(&[]).await?, 2, "one archive for each revision, whichever of its writers was faster");
    drop(held);
    assert_eq!(retained(&[first.digest()]).await?, 1);
    assert_eq!(retained(&[]).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_reloader_takes_the_place_of_the_build_of_its_app() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), SOURCE, &[]).await?;
    shell(home.path(), r#"echo '{"packageManager":"pnpm@12.23.0","scripts":{"build":"bundle","dev":"serve"}}' > package.json"#, &[]).await?;
    let [restart, reload] = [developed(home.path(), Reaction::Restart).await?, developed(home.path(), Reaction::Reload).await?];
    assert_matches!(archived(&restart, archives.path()).await, Err(BuildError::Unoffered { .. }), "a build needs a builder");
    assert!(archived(&reload, archives.path()).await?.contains_key("app/server.js"));
    let site = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, static_files: Some("dist".into()), .. };
    let site = followed(home.path(), Content::Application(site), Reaction::Reload, &[]).await?;
    assert_matches!(archived(&site, archives.path()).await, Err(BuildError::Unoffered { .. }), "a file server has no reloader that builds");
    assert_eq!(restart.image().digest(), reload.image().digest(), "both run from one image");
    Ok(())
}

#[rstest]
#[case::file_no_copy_names("cmd/main.go", ".", "/app", false, Some("app/cmd/main.go"))]
#[case::file_a_copy_names("go.mod", ".", "/app", true, Some("app/go.mod"))]
#[case::file_a_pattern_names("go.sum", ".", "/app", true, Some("app/go.sum"))]
#[case::file_in_a_folder_a_copy_names("docs/legal/text.md", ".", "/app", true, Some("app/docs/legal/text.md"))]
#[case::file_beside_that_folder("docs/draft.md", ".", "/app", false, Some("app/docs/draft.md"))]
#[case::manifest_no_copy_names("package.json", ".", "/app", true, Some("app/package.json"))]
#[case::toolchain_no_copy_names("rust-toolchain.toml", ".", "/app", true, Some("app/rust-toolchain.toml"))]
#[case::file_beside_the_synchronized_folder("assets/logo.svg", "cmd", "/app/cmd", true, None)]
#[case::synchronized_file("assets/logo.svg", "assets/logo.svg", "/srv/logo.svg", false, Some("srv/logo.svg"))]
#[tokio::test]
async fn a_dockerfile_builds_again_for_what_its_steps_name_and_gets_the_rest_as_files(
    #[case] edited: &str,
    #[case] source: &str,
    #[case] place: &str,
    #[case] builds: bool,
    #[case] arrives: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), FOLDERS, &[]).await?;
    let develop = async || followed(home.path(), synchronized("Dockerfile", &[(source, place)]), Reaction::Restart, &["/", "/go.mod", "/go.su[m]", "/docs/legal"]).await;
    let before = develop().await?;
    shell(home.path(), r#"echo edited > "$1"; echo noise > run.log"#, &[edited]).await?;
    let after = develop().await?;
    assert_eq!(after.image().digest() != before.image().digest(), builds, "image after an edit of `{edited}`");
    let files = archived(&after, archives.path()).await?;
    let edits = files.iter().filter(|(_, (text, _))| text == "edited\n").map(|(path, _)| path.as_str()).collect::<Vec<_>>();
    assert_eq!(edits, arrives.into_iter().collect::<Vec<_>>());
    assert!(!files.contains_key("app/run.log"), "ignore rules hold for synchronized files");
    Ok(())
}

#[tokio::test]
async fn a_dockerfile_with_synchronized_files_is_refused_while_no_engine_says_what_it_reads() -> Result<(), Box<dyn Error>> {
    let (home, readings) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), FOLDERS, &[]).await?;
    let (docker, registry) = (Docker::connect(Host::socket(&readings.path().join("docker.sock")))?, Client::default());
    let evaluator = Evaluator { cache: Cache::new(readings.path().join("answers"), home.path().to_owned()), namespace: Namespace::new("zirbana-build-tests"), .. };
    let (working, platform) = (WorkingTree::read(home.path(), None).await?, platforms::new(Os::Linux, Arch::Amd64, None));
    let develop = async |sync: &[(&str, &str)]| {
        let paths = async |capture: &Capture| evaluator.paths(&docker, &platform, &registry, "web", capture).await;
        working.develop(&Image { content: synchronized("Dockerfile", sync), .. }, &platform, Reaction::Restart, unasked, paths).await
    };
    assert_matches!(develop(&[("cmd", "/app/cmd")]).await, Err(BuildError::Docker(failure)) if failure.is_stopped());
    assert_matches!(develop(&[]).await, Ok(_), "nobody is asked for a Dockerfile that is built whole");
    Ok(())
}

#[tokio::test]
async fn a_file_arrives_at_the_place_of_each_synchronized_folder_around_it() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), "mkdir -p api/settings; echo 'FROM scratch\nCOPY api /srv/api\nCOPY api/settings /etc/api' > Dockerfile; echo text > api/settings/app.toml", &[]).await?;
    let content = synchronized("Dockerfile", &[("api", "/srv/api"), ("api/settings", "/etc/api")]);
    let development = followed(home.path(), content, Reaction::Restart, &["/api", "/api/settings"]).await?;
    let files = archived(&development, archives.path()).await?;
    let arrived = files.iter().filter(|(_, (text, _))| text == "text\n").map(|(path, _)| path.as_str()).collect::<Vec<_>>();
    assert_eq!(arrived, ["etc/api/app.toml", "srv/api/settings/app.toml"]);
    Ok(())
}

#[tokio::test]
async fn a_served_folder_changes_beside_its_file_server_and_brings_nothing_else() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), "mkdir -p site/assets; echo first > site/index.html; echo mark > site/assets/logo.svg; echo beside > notes.txt", &[]).await?;
    let site = async || followed(home.path(), Content::Files("./site".into()), Reaction::Restart, &[]).await;
    let before = site().await?;
    shell(home.path(), "echo second > site/index.html; rm site/assets/logo.svg; echo other > notes.txt", &[]).await?;
    let after = site().await?;
    assert_eq!(after.image().digest(), before.image().digest());
    let texts = async |development: &Development| {
        Ok::<_, BuildError>(archived(development, archives.path()).await?.into_iter().filter(|(_, (text, _))| !text.is_empty()).map(|(path, (text, _))| (path, text)).collect::<Vec<_>>())
    };
    let named = |files: &[(&str, &str)]| files.iter().map(|&(path, text)| (path.to_owned(), text.to_owned())).collect::<Vec<_>>();
    assert_eq!(texts(&before).await?, named(&[("public/assets/logo.svg", "mark\n"), ("public/index.html", "first\n")]));
    assert_eq!(texts(&after).await?, named(&[("public/index.html", "second\n")]));
    Ok(())
}

#[tokio::test]
async fn a_folder_is_synchronized_from_the_context_of_its_dockerfile_alone() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), "mkdir api shared; echo 'FROM scratch' > api/Dockerfile; echo text > shared/word.txt", &[]).await?;
    let refused = followed(home.path(), synchronized("api/Dockerfile", &[("shared", "/shared")]), Reaction::Restart, &[]).await;
    assert_matches!(refused, Err(BuildError::Ecosystem(EcosystemError::OutsideContext { path, context })) if path == Path::new("shared") && context == Path::new("api"));
    Ok(())
}
