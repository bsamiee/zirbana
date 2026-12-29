use core::assert_matches;
use core::error::Error;
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;

use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Os};
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Application, Build, BuildError, Content, Destination, Development, DevelopmentStage, Dockerfile, Ecosystem, EcosystemError, Image, Reaction, WorkingTree};
use zirbana_registry::{AuthConfig, Client, platforms};

use crate::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const SOURCE: &str = r#"echo '{"packageManager":"pnpm@12.23.0"}' > package.json
echo "{lockfileVersion: '9.0', importers: {.: {}}}" > pnpm-lock.yaml
echo 'serve()' > server.js"#;

const GO: &str = r#"mkdir -p cmd assets
echo 'FROM golang:1.26 AS tools
WORKDIR /app
COPY go.mod go.su[m] ./
RUN --mount=type=bind,source=tools.txt,target=tools.txt go mod download
FROM tools AS dev
COPY . .
CMD ["air"]
FROM tools AS release
COPY cmd ./cmd
RUN go build ./cmd' > Dockerfile
echo 'module shop' > go.mod; echo sums > go.sum; echo air > tools.txt; echo '*.log' > .dockerignore
echo one > assets/logo.svg; echo 'package main' > cmd/main.go"#;

const PYTHON: &str = r#"mkdir -p src/shop
echo 'def main(): ...' > src/shop/main.py
echo '[project]
name = "shop"
version = "0.1.0"
[project.scripts]
shop = "shop.main:main"
[build-system]
requires = ["hatchling"]
[tool.uv]
cache-keys = [{ file = "messages/*.proto" }]' > pyproject.toml"#;

async fn followed(folder: &Path, content: Content, reaction: Reaction, earlier: Option<&Development>) -> Result<Development, BuildError> {
    let image = Image { content, platforms: nev![platforms::new(Os::Linux, Arch::Amd64, None)], .. };
    WorkingTree::read(folder, None).await?.develop(&image, reaction, earlier, async |_: Evaluation<'_>| Ok(Vec::new())).await
}

async fn developed(folder: &Path, reaction: Reaction, earlier: Option<&Development>) -> Result<Development, BuildError> {
    let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, .. };
    followed(folder, Content::Application(application), reaction, earlier).await
}

async fn archived(development: &Development, archives: &Path) -> Result<BTreeMap<String, (String, u64)>, BuildError> {
    let (registry, repository) = (Client::new(AuthConfig::default()), Reference::with_tag("docker.io".to_owned(), "zirbana/shop".to_owned(), String::new()));
    let build = Build { registry: &registry, repository: &repository, destination: Destination::Registry(&[]), .. };
    let revision = development.revision(archives, &build).await?;
    let mut files = tar::Archive::new(fs_err::File::open(revision.archive)?);
    let read = |entry: io::Result<tar::Entry<'_, _>>| {
        let mut entry = entry?;
        let (path, time, mut text) = (entry.path()?.display().to_string(), entry.header().mtime()?, String::new());
        entry.read_to_string(&mut text)?;
        Ok((path, (text, time)))
    };
    Ok(files.entries()?.map(read).collect::<io::Result<_>>()?)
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
    let before = developed(home.path(), Reaction::Restart, None).await?;
    assert_eq!(developed(home.path(), Reaction::Restart, Some(&before)).await?.digest(), before.digest(), "nothing changed");
    shell(home.path(), edit, &[]).await?;
    let after = developed(home.path(), Reaction::Restart, Some(&before)).await?;
    assert_eq!(after.digest(), developed(home.path(), Reaction::Restart, None).await?.digest(), "with and without an earlier reading");
    assert_ne!(after.digest(), before.digest(), "`{edit}` is a revision of its own");
    assert_eq!(after.image().definition().digest() != before.image().definition().digest(), installs, "`{edit}`");
    Ok(())
}

#[rstest]
#[case::module("echo 'def main(): serve()' > src/shop/main.py", [false, false])]
#[case::module_beside_it("echo > src/shop/routes.py", [false, false])]
#[case::package_beside_it("mkdir src/billing; echo > src/billing/__init__.py", [false, true])]
#[case::script("sed -i 's/shop.main:main/shop.main:run/' pyproject.toml", [false, true])]
#[case::compiled_module("echo 'int answer;' > src/shop/_core.c", [false, true])]
#[case::file_the_project_names("mkdir messages; echo > messages/order.proto", [false, true])]
#[case::linter_setting("echo '[tool.ruff]' >> pyproject.toml", [false, true])]
#[case::dependency("sed -i '/^version/a dependencies = [\"iniconfig\"]' pyproject.toml", [true, true])]
#[tokio::test]
async fn a_python_package_is_installed_again_only_after_an_edit_its_editable_install_reads(
    #[case] edit: &str,
    #[case] changed: [bool; 2],
    #[values(("uv.lock", "package = [{ name = 'shop', source = { editable = '.' } }]"), ("poetry.lock", "package = []"), ("pylock.toml", "packages = []"), ("requirements.txt", ""))] lock: (
        &str,
        &str,
    ),
) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), PYTHON, &[]).await?;
    fs_err::write(home.path().join(lock.0), lock.1)?;
    let read = async || {
        let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Python { folder: ".".into() }, .. };
        let development = followed(home.path(), Content::Application(application), Reaction::Restart, None).await?;
        let installation = development.archives().nth(1).cloned().ok_or("an archive of the installation")?;
        Ok::<_, Box<dyn Error>>((development.image().definition().digest(), installation, development.digest().clone()))
    };
    let (image, installation, revision) = read().await?;
    shell(home.path(), edit, &[]).await?;
    let (edited_image, edited_installation, edited) = read().await?;
    assert_eq!([edited_image != image, edited_installation != installation], changed, "image and installation after `{edit}` under `{}`", lock.0);
    assert_ne!(edited, revision, "`{edit}` is a revision of its own");
    Ok(())
}

#[tokio::test]
async fn a_project_with_nothing_to_run_is_packed_without_a_builder_and_dates_files_by_their_content() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), SOURCE, &[]).await?;
    let first = archived(&developed(home.path(), Reaction::Restart, None).await?, archives.path()).await?;
    shell(home.path(), "echo 'edited()' > server.js", &[]).await?;
    let second = archived(&developed(home.path(), Reaction::Restart, None).await?, archives.path()).await?;
    let [before, after] = [&first, &second].map(|files| files.get("app/server.js"));
    assert_eq!([before, after].map(|file| file.map(|(text, _)| text.as_str())), [Some("serve()\n"), Some("edited()\n")]);
    assert_ne!(before.map(|(_, time)| time), after.map(|(_, time)| time), "a program that compares times sees the edit");
    assert_eq!(first.get("app/pnpm-lock.yaml"), second.get("app/pnpm-lock.yaml"));
    Ok(())
}

#[tokio::test]
async fn a_reloader_takes_the_place_of_the_build_of_its_app() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), SOURCE, &[]).await?;
    shell(home.path(), r#"echo '{"packageManager":"pnpm@12.23.0","scripts":{"build":"bundle","dev":"serve"}}' > package.json"#, &[]).await?;
    let [restart, reload] = [developed(home.path(), Reaction::Restart, None).await?, developed(home.path(), Reaction::Reload, None).await?];
    assert_matches!(archived(&restart, archives.path()).await, Err(BuildError::Unoffered { .. }), "a build needs a builder");
    assert!(archived(&reload, archives.path()).await?.contains_key("app/server.js"));
    let site = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, .. };
    let site = followed(home.path(), Content::Files { folder: "dist".into(), from: Some(site) }, Reaction::Reload, None).await?;
    assert_matches!(archived(&site, archives.path()).await, Err(BuildError::Unoffered { .. }), "a file server has no reloader that builds");
    assert_eq!(restart.image().definition().digest(), reload.image().definition().digest(), "both run from one image");
    Ok(())
}

#[rstest]
#[case::source_another_stage_copies("cmd/main.go", ".", "/app", false, Some("app/cmd/main.go"))]
#[case::file_a_step_names("go.mod", ".", "/app", true, Some("app/go.mod"))]
#[case::file_a_pattern_names("go.sum", ".", "/app", true, Some("app/go.sum"))]
#[case::file_a_mount_names("tools.txt", ".", "/app", true, Some("app/tools.txt"))]
#[case::manifest_no_step_names("package.json", ".", "/app", true, Some("app/package.json"))]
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
    shell(home.path(), GO, &[]).await?;
    let stage = DevelopmentStage { target: Some("dev".to_owned()), sync: [(source.into(), place.to_owned())].into() };
    let dockerfile = Dockerfile { path: "Dockerfile".into(), target: Some("release".to_owned()), develop: Some(stage), .. };
    let develop = async || followed(home.path(), Content::Dockerfile(dockerfile.clone()), Reaction::Restart, None).await;
    let before = develop().await?;
    shell(home.path(), r#"echo edited > "$1"; echo noise > run.log"#, &[edited]).await?;
    let after = develop().await?;
    assert_eq!(after.image().definition().digest() != before.image().definition().digest(), builds, "image after an edit of `{edited}`");
    let files = archived(&after, archives.path()).await?;
    let edits = files.iter().filter(|(_, (text, _))| text == "edited\n").map(|(path, _)| path.as_str()).collect::<Vec<_>>();
    assert_eq!(edits, arrives.into_iter().collect::<Vec<_>>());
    assert!(!files.contains_key("app/run.log"), "ignore rules hold for synchronized files");
    Ok(())
}

#[tokio::test]
async fn a_served_folder_changes_beside_its_file_server_and_brings_nothing_else() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), "mkdir -p site/assets; echo first > site/index.html; echo mark > site/assets/logo.svg; echo beside > notes.txt", &[]).await?;
    let site = async || followed(home.path(), Content::Files { folder: "./site".into(), from: None }, Reaction::Restart, None).await;
    let before = site().await?;
    shell(home.path(), "echo second > site/index.html; rm site/assets/logo.svg; echo other > notes.txt", &[]).await?;
    let after = site().await?;
    assert_eq!(after.image().definition().digest(), before.image().definition().digest());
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
    let stage = DevelopmentStage { sync: [("shared".into(), "/shared".to_owned())].into(), .. };
    let dockerfile = Dockerfile { path: "api/Dockerfile".into(), develop: Some(stage), .. };
    let refused = followed(home.path(), Content::Dockerfile(dockerfile), Reaction::Restart, None).await;
    assert_matches!(refused, Err(BuildError::Ecosystem(EcosystemError::OutsideContext { path, context })) if path == Path::new("shared") && context == Path::new("api"));
    Ok(())
}
