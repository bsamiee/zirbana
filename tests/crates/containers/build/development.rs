use core::assert_matches;
use core::error::Error;
use std::collections::{BTreeMap, HashSet};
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
    Application, Archives, Build, BuildError, Content, Development, DevelopmentStage, Dockerfile, Ecosystem, EcosystemError, Evaluation, Image, LockedRevision, Reaction, WorkingTree,
};
use zirbana_registry::{AuthConfig, Client, platforms};

use crate::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const SOURCE: &str = r#"echo '{"packageManager":"pnpm@12.23.0"}' > package.json
echo "{lockfileVersion: '9.0', importers: {.: {}}}" > pnpm-lock.yaml
echo 'serve()' > server.js"#;

const GO: &str = r#"mkdir -p cmd assets docs/legal
echo 'FROM golang:1.26 AS tools
WORKDIR /app
COPY go.mod go.su[m] ./
RUN --mount=type=bind,source=tools.txt,target=tools.txt go mod download
ARG GUIDE=guide
ARG PAGE=none
COPY docs/$GUIDE.md docs/${PAGE}.md docs/$TERMS/text.md /docs/
FROM tools AS dev
COPY . .
CMD ["air"]
FROM tools AS release
COPY cmd ./cmd
RUN go build ./cmd' > Dockerfile
echo 'module shop' > go.mod; echo sums > go.sum; echo air > tools.txt; echo '*.log' > .dockerignore
echo one > assets/logo.svg; echo 'package main' > cmd/main.go
for page in guide page draft legal/text; do echo one > docs/$page.md; done"#;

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

async fn followed(folder: &Path, content: Content, reaction: Reaction, earlier: Option<&Development>) -> Result<Development, BuildError> {
    let platform = platforms::new(Os::Linux, Arch::Amd64, None);
    WorkingTree::read(folder, None).await?.develop(&Image { content, .. }, &platform, reaction, earlier, async |_: Evaluation<'_>| Ok(Vec::new())).await
}

async fn developed(folder: &Path, reaction: Reaction, earlier: Option<&Development>) -> Result<Development, BuildError> {
    let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, .. };
    followed(folder, Content::Application(application), reaction, earlier).await
}

async fn installed(folder: &Path, command: Option<&NEVec<String>>) -> Result<[Digest; 3], Box<dyn Error>> {
    let (ecosystem, inputs) = (Ecosystem::Python { folder: ".".into() }, Some(["schemas".into()].into()));
    let application = Application { project: "shop".to_owned(), ecosystem, command: command.cloned(), inputs, .. };
    let development = followed(folder, Content::Application(application), Reaction::Restart, None).await?;
    let installation = development.archives().nth(1).cloned().ok_or("an archive of the installation")?;
    Ok([development.image().digest(), installation, development.digest().clone()])
}

async fn packed(development: &Development, archives: &Path) -> Result<LockedRevision, BuildError> {
    development.revision(&Archives::new(archives.to_owned()), &Build { builders: &[], registry: &Client::new(AuthConfig::default()), .. }).await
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
    assert_eq!(after.image().digest() != before.image().digest(), installs, "`{edit}`");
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
        working.develop(&image, &platform, Reaction::Restart, None, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await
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
async fn an_archive_stays_while_a_revision_holds_it_or_somebody_needs_it() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), SOURCE, &[]).await?;
    let first = developed(home.path(), Reaction::Restart, None).await?;
    shell(home.path(), "echo 'edited()' > server.js", &[]).await?;
    let second = developed(home.path(), Reaction::Restart, None).await?;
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
    let [restart, reload] = [developed(home.path(), Reaction::Restart, None).await?, developed(home.path(), Reaction::Reload, None).await?];
    assert_matches!(archived(&restart, archives.path()).await, Err(BuildError::Unoffered { .. }), "a build needs a builder");
    assert!(archived(&reload, archives.path()).await?.contains_key("app/server.js"));
    let site = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, .. };
    let site = followed(home.path(), Content::Files { folder: "dist".into(), from: Some(site) }, Reaction::Reload, None).await?;
    assert_matches!(archived(&site, archives.path()).await, Err(BuildError::Unoffered { .. }), "a file server has no reloader that builds");
    assert_eq!(restart.image().digest(), reload.image().digest(), "both run from one image");
    Ok(())
}

#[rstest]
#[case::source_another_stage_copies("cmd/main.go", ".", "/app", false, Some("app/cmd/main.go"))]
#[case::file_a_step_names("go.mod", ".", "/app", true, Some("app/go.mod"))]
#[case::file_a_pattern_names("go.sum", ".", "/app", true, Some("app/go.sum"))]
#[case::file_a_mount_names("tools.txt", ".", "/app", true, Some("app/tools.txt"))]
#[case::manifest_no_step_names("package.json", ".", "/app", true, Some("app/package.json"))]
#[case::file_the_default_of_an_argument_names("docs/guide.md", ".", "/app", true, Some("app/docs/guide.md"))]
#[case::file_an_argument_of_the_build_names("docs/page.md", ".", "/app", true, Some("app/docs/page.md"))]
#[case::file_behind_a_variable_nobody_states("docs/legal/text.md", ".", "/app", true, Some("app/docs/legal/text.md"))]
#[case::file_beside_those("docs/draft.md", ".", "/app", false, Some("app/docs/draft.md"))]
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
    let arguments = [("PAGE".parse()?, "page".to_owned())].into();
    let dockerfile = Dockerfile { path: "Dockerfile".into(), target: Some("release".to_owned()), arguments, develop: Some(stage), .. };
    let develop = async || followed(home.path(), Content::Dockerfile(dockerfile.clone()), Reaction::Restart, None).await;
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

#[rstest]
#[case::argument_over_an_earlier_variable("FROM alpine\nENV DIR=beside\nARG DIR=named\nCOPY src/$DIR /x", true, false)]
#[case::argument_nobody_states_leaves_the_variable("FROM alpine\nENV DIR=named\nARG DIR\nCOPY src/$DIR /x", true, false)]
#[case::argument_with_an_unknown_default_keeps_it("ARG DIR=beside\nFROM alpine\nARG DIR=$HOME\nCOPY src/$DIR /x", true, true)]
#[case::variable_of_an_earlier_stage_over_its_argument("FROM scratch AS base\nENV DIR=named\nARG DIR=beside\nFROM base\nCOPY src/$DIR /x", true, false)]
#[case::argument_of_an_earlier_stage("FROM scratch AS base\nARG DIR=named\nFROM base\nCOPY src/$DIR /x", true, false)]
#[case::argument_its_base_image_may_set_too("FROM alpine AS base\nARG DIR=named\nFROM base\nCOPY src/$DIR /x", true, true)]
#[expect(clippy::literal_string_with_formatting_args, reason = "the braces are a variable of the Dockerfile")]
#[case::variable_without_an_equals_sign("FROM alpine\nENV DIR named and more\nENV NAME=${DIR:+named}\nCOPY src/$NAME /x", true, false)]
#[expect(clippy::literal_string_with_formatting_args, reason = "the braces are a variable of the Dockerfile")]
#[case::variable_taken_away("FROM alpine\nENV DIR=beside\nENV --unset DIR\nCOPY src/${DIR:-named} /x", true, false)]
#[case::arguments_that_see_the_one_before("FROM alpine\nARG FIRST=named DIR=$FIRST\nCOPY src/$DIR /x", true, false)]
#[case::variables_that_see_the_earlier_value("FROM alpine\nENV FIRST=named\nENV FIRST=beside DIR=$FIRST\nCOPY src/$DIR /x", true, false)]
#[expect(clippy::literal_string_with_formatting_args, reason = "the braces are a variable of the Dockerfile")]
#[case::default_in_place_of_an_empty_value("FROM alpine\nARG DIR=\nCOPY src/${DIR:-named} /x", true, false)]
#[case::empty_value_that_is_set("FROM alpine\nARG DIR=\nCOPY src/named${DIR-beside} /x", true, false)]
#[case::expression_without_an_answer("FROM alpine\nARG DIR=named.go\nCOPY src/${DIR%.go} /x", true, true)]
#[case::text_in_single_quotes("FROM alpine\nARG DIR=beside\nARG TEXT='$DIR'\nCOPY src/named src/$TEXT /x", true, false)]
#[case::escaped_reference("FROM alpine\nARG DIR=beside\nCOPY src/named src/\\$DIR /x", true, false)]
#[case::escape_the_first_line_states("# escape=`\nFROM alpine\nARG DIR=beside\nCOPY src/named src/`$DIR /x", true, false)]
#[case::trigger_of_an_earlier_stage("FROM scratch AS base\nONBUILD COPY src/named /x\nFROM base", true, false)]
#[case::parent_of_the_context("FROM alpine\nCOPY ../src/named /x", true, false)]
#[case::mount_with_options_in_capitals("FROM alpine\nRUN --mount=TYPE=bind,Source=src/named,target=/x true", true, false)]
#[case::mount_in_quotes("FROM alpine\nRUN --mount=type=bind,source=\"src/named\",target=/x true", true, true)]
#[case::secret_in_quotes("FROM alpine\nRUN --mount=type=secret,id=\"named\" true", false, false)]
#[tokio::test]
async fn a_step_reads_what_buildkit_makes_of_its_variables_and_anything_where_only_an_image_knows_one(
    #[case] recipe: &str,
    #[case] reads_named: bool,
    #[case] reads_beside: bool,
) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), "mkdir src; echo one > src/named; echo one > src/beside; printf '%s\\n' \"$1\" > Dockerfile", &[recipe]).await?;
    let stage = DevelopmentStage { sync: [("src".into(), "/src".to_owned())].into(), .. };
    let image = async || {
        let dockerfile = Dockerfile { path: "Dockerfile".into(), develop: Some(stage.clone()), .. };
        Ok::<_, BuildError>(followed(home.path(), Content::Dockerfile(dockerfile), Reaction::Restart, None).await?.image().digest())
    };
    let before = image().await?;
    for (file, is_read) in [("src/named", reads_named), ("src/beside", reads_beside)] {
        shell(home.path(), "echo edited > \"$1\"", &[file]).await?;
        assert_eq!(image().await? != before, is_read, "`{file}` in\n{recipe}");
        shell(home.path(), "echo one > \"$1\"", &[file]).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_file_arrives_at_the_place_of_each_synchronized_folder_around_it() -> Result<(), Box<dyn Error>> {
    let (home, archives) = (TempDir::new()?, TempDir::new()?);
    shell(home.path(), "mkdir -p api/settings; echo 'FROM scratch\nCOPY api /srv/api\nCOPY api/settings /etc/api' > Dockerfile; echo text > api/settings/app.toml", &[]).await?;
    let sync = [("api", "/srv/api"), ("api/settings", "/etc/api")].map(|(source, place)| (source.into(), place.to_owned()));
    let dockerfile = Dockerfile { path: "Dockerfile".into(), develop: Some(DevelopmentStage { sync: sync.into(), .. }), .. };
    let development = followed(home.path(), Content::Dockerfile(dockerfile), Reaction::Restart, None).await?;
    let files = archived(&development, archives.path()).await?;
    let arrived = files.iter().filter(|(_, (text, _))| text == "text\n").map(|(path, _)| path.as_str()).collect::<Vec<_>>();
    assert_eq!(arrived, ["etc/api/app.toml", "srv/api/settings/app.toml"]);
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
    let stage = DevelopmentStage { sync: [("shared".into(), "/shared".to_owned())].into(), .. };
    let dockerfile = Dockerfile { path: "api/Dockerfile".into(), develop: Some(stage), .. };
    let refused = followed(home.path(), Content::Dockerfile(dockerfile), Reaction::Restart, None).await;
    assert_matches!(refused, Err(BuildError::Ecosystem(EcosystemError::OutsideContext { path, context })) if path == Path::new("shared") && context == Path::new("api"));
    Ok(())
}
