use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::process::Command;

use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::{Application, Archives, Build, BuildError, Builder, Capture, Content, DevelopmentStage, Dockerfile, Ecosystem, Evaluator, Image, Reaction, Variable, WorkingTree};
use zirbana_docker::{Docker, containers::temporary::IMAGES};
use zirbana_docker_tests::{docker as command, unique_name};
use zirbana_filesystem::Cache;
use zirbana_registry::{Client, PinnedImage};

use super::{Outcome, application, checkout, engine, evaluating, evaluator, image, loaded, repository};
use crate::{capture, shell, wrote};

// --- [TYPES] ---------------------------------------------------------------------------

struct Session {
    docker: Docker,
    repository: Reference,
    home: TempDir,
    archives: TempDir,
}

impl Session {
    fn new() -> Outcome<Self> { Ok(Self { docker: engine()?, repository: repository()?, home: TempDir::new()?, archives: TempDir::new()? }) }

    async fn of(fixture: &str) -> Outcome<Self> {
        let session = Self::new()?;
        shell(session.home.path(), r#"cp -R "$1/." ."#, &[&checkout(fixture).display().to_string()]).await?;
        Ok(session)
    }

    fn replace(&self, file: &str, former: &str, next: &str) -> io::Result<()> {
        let file = self.home.path().join(file);
        fs_err::write(&file, fs_err::read_to_string(&file)?.replace(former, next))
    }

    async fn run(&self, content: &Content, reaction: Reaction, program: &[&str]) -> Outcome<(PinnedImage, [String; 2])> {
        let Self { docker, repository, home, archives } = self;
        let (platform, evaluator, registry, builders) = (docker.daemon().await?.platform, evaluator()?, Client::default(), [Builder::docker(docker).await?]);
        let paths = async |capture: &Capture| evaluator.paths(docker, &platform, &registry, "web", capture).await;
        let working = WorkingTree::read(home.path(), None).await?;
        let development = working.develop(&image(content.clone()), &platform, reaction, evaluating(docker, &platform, BTreeMap::new())?, paths).await?;
        let image = Box::pin(loaded(docker, &development.image, repository)).await?;
        let build = Build { builders: &builders, registry: &registry, .. };
        let locked = Box::pin(development.revision(&Archives { folder: archives.path().to_owned() }, &build)).await?;
        let (name, digest) = (unique_name("zirbana-build-run")?, image.digest.to_string());
        command(&[["create", "--name", &name, &digest].as_slice(), program].concat(), "")?;
        let copied = Command::new("docker").args(["cp", "-", &format!("{name}:/")]).stdin(fs_err::File::open(&locked.revision.archive)?.into_file()).output()?;
        let ended = Command::new("docker").args(["start", "--attach", &name]).output()?;
        let failed = [&copied, &ended].into_iter().find(|output| !output.status.success());
        failed.map_or(Ok(()), |output| Err(io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned())))?;
        Ok((image, [String::from_utf8(ended.stdout)?, String::from_utf8(ended.stderr)?]))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::pnpm("node")]
#[case::npm("npm")]
#[case::yarn("yarn")]
#[case::bun("bun")]
#[tokio::test]
async fn an_edited_library_reaches_the_app_in_the_image_that_was_there(#[case] fixture: &str) -> Outcome<()> {
    let (session, app) = (Session::of(fixture).await?, Content::Application(application(Ecosystem::Node { folder: "apps/portfolio".into(), .. })));
    let (image, built) = session.run(&app, Reaction::Restart, &["node", "dist/server.js"]).await?;
    assert_eq!(built, ["ui 37\n", ""]);

    session.replace("packages/ui/index.js", "ui", "edited")?;
    let edited = (image, ["edited 37\n".to_owned(), String::new()]);
    assert_eq!(session.run(&app, Reaction::Restart, &["node", "dist/server.js"]).await?, edited);
    assert_eq!(session.run(&app, Reaction::Reload, &["node", "zirbana/server.js"]).await?, edited, "the sources themselves, as a reloader runs them beside the library it was built");
    Ok(())
}

#[tokio::test]
async fn a_build_script_that_fails_says_so_once_and_leaves_no_archive() -> Outcome<()> {
    let (session, app) = (Session::of("node").await?, Content::Application(application(Ecosystem::Node { folder: "apps/portfolio".into(), .. })));
    session.replace("apps/portfolio/package.json", "cp -R zirbana/. dist", "printf 'no %s' bundle && exit 3")?;
    let failure = session.run(&app, Reaction::Restart, &["true"]).await.err().ok_or("a build that fails")?.downcast::<BuildError>()?;
    assert_matches!(&*failure, BuildError::Solve { code: Some(_), output, .. } if output.matches("no bundle").count() == 1, "what the script printed, through its package manager");
    assert_eq!(fs_err::read_dir(session.archives.path())?.count(), 0);
    Ok(())
}

#[rstest]
#[case::uv("services/apps/ingest", "services/packages/lib/lib/word.py", "lib 37 pluggy\n", &["ingest"], &["uv", "run", "ingest"], 1)]
#[case::poetry("poetry/shop", "geo/src/geo/__init__.py", "geo 37 pluggy\n", &["shop"], &["poetry", "run", "shop"], 1)]
#[case::pylock("pylock/shop", "geo/src/geo/__init__.py", "geo 37 pluggy\n", &["shop"], &["shop"], 1)]
#[case::hashed_requirements("requirements/shop", "requirements/shop/shop/word.py", "shop 37\n", &["python", "-m", "shop"], &["python", "-m", "shop"], 0)]
#[tokio::test]
async fn an_edited_python_library_reaches_the_app_that_was_installed_once(
    #[case] folder: &str,
    #[case] library: &str,
    #[case] printed: &str,
    #[case] program: &[&str],
    #[case] watcher: &[&str],
    #[case] installations: usize,
) -> Outcome<()> {
    let (session, app) = (Session::of("python").await?, Content::Application(application(Ecosystem::Python { folder: folder.into() })));
    let (image, installed) = session.run(&app, Reaction::Restart, program).await?;
    assert_eq!(installed, [printed, ""], "with the group `dev` where the lockfile has one");

    let word = printed.split(' ').next().unwrap_or_default();
    session.replace(library, &format!("\"{word}\""), "\"edited\"")?;
    let edited = (image, [printed.replace(word, "edited"), String::new()]);
    assert_eq!(session.run(&app, Reaction::Restart, program).await?, edited);
    assert_eq!(session.run(&app, Reaction::Reload, watcher).await?, edited, "through the package manager, which finds nothing to install");
    assert_eq!(fs_err::read_dir(session.archives.path())?.count(), 2 + installations, "one archive for each edit and one for what was installed");
    Ok(())
}

#[tokio::test]
async fn an_own_build_of_a_python_app_runs_on_the_packages_that_were_installed_before_the_edit() -> Outcome<()> {
    const BUILD: &str = "stat -c %y /venv/lib/python*/site-packages/ingest-*.dist-info/RECORD > built && ingest >> built";
    let command = Some(nev!["uv".to_owned(), "run".to_owned(), "sh".to_owned(), "-c".to_owned(), BUILD.to_owned()]);
    let app = Content::Application(Application { command, ..application(Ecosystem::Python { folder: "services/apps/ingest".into() }) });
    let (session, program) = (Session::of("python").await?, ["cat", "/app/services/built"]);
    let (image, built) = session.run(&app, Reaction::Restart, &program).await?;
    assert_eq!(built[0].lines().nth(1), Some("lib 37 pluggy"), "{built:?}");

    session.replace("services/packages/lib/lib/word.py", "\"lib\"", "\"edited\"")?;
    let edited = (image, built.map(|printed| printed.replace("lib 37", "edited 37")));
    assert_eq!(session.run(&app, Reaction::Restart, &program).await?, edited, "the build sees the edit, and packages with the time of their first installation");
    Ok(())
}

#[rstest]
#[case::rust("rust", Ecosystem::Rust { folder: "apps/tiler".into(), binary: None }, "crates/geo/lib.rs", "geo", &["tiler"], &["sh", "-c", "cargo check --offline --workspace && cargo run --offline"])]
#[case::dotnet_with_a_newer_sdk_in_the_catalog("dotnet", Ecosystem::Dotnet { project: "apps/api/Api.csproj".into() }, "libs/Shared/Word.cs", "shared", &["./Api"], &["dotnet", "run"])]
#[tokio::test]
async fn a_compiled_app_runs_each_edit_in_the_image_that_was_there_and_a_watcher_gets_the_sources(
    #[case] fixture: &str,
    #[case] ecosystem: Ecosystem,
    #[case] library: &str,
    #[case] word: &str,
    #[case] program: &[&str],
    #[case] watcher: &[&str],
) -> Outcome<()> {
    let (session, app) = (Session::of(fixture).await?, Content::Application(application(ecosystem)));
    let file = Path::new(library).file_name().and_then(|name| name.to_str()).ok_or("a file name")?;
    let (image, built) = session.run(&app, Reaction::Restart, program).await?;
    assert_eq!(built, [format!("{word} 37\n"), String::new()]);

    session.replace(library, word, "edited")?;
    assert_eq!(session.run(&app, Reaction::Restart, program).await?, (image.clone(), ["edited 37\n".to_owned(), String::new()]));

    session.replace(library, "\"edited\"", "\"edited\"\"")?;
    let failure = session.run(&app, Reaction::Restart, program).await.err().ok_or("a compile that fails")?.downcast::<BuildError>()?;
    assert_matches!(&*failure, BuildError::Solve { code: Some(_), output, .. } if output.contains(file), "the compiler names the file");

    session.replace(library, "\"edited\"\"", &format!("\"{word}\" "))?;
    assert_eq!(session.run(&app, Reaction::Restart, program).await?, (image, built), "one blank apart from the first source, with no output of the edits in between");
    let (_, [watched, _]) = session.run(&app, Reaction::Reload, watcher).await?;
    assert_eq!(watched, format!("{word} 37\n"));
    Ok(())
}

#[tokio::test]
async fn a_dockerfile_that_copies_a_synchronized_folder_builds_without_its_files_and_runs_with_them() -> Outcome<()> {
    let (session, recipe) = (Session::new()?, format!("FROM {}\nUSER 0\nCOPY src /srv/src\nCOPY words.txt /srv/words.txt\nRUN ls -A /srv/src > /built\nENTRYPOINT [\"cat\"]\n", IMAGES.curl));
    wrote(session.home.path(), [("src/page.txt", "first\n"), ("words.txt", "words\n"), ("Dockerfile", recipe.as_str())]).await?;
    let sync = [("src", "/srv/src"), ("words.txt", "/srv/words.txt")].map(|(source, place)| (source.into(), place.to_owned()));
    let content = Content::Dockerfile(Dockerfile { path: "Dockerfile".into(), develop: Some(DevelopmentStage { sync: sync.into(), .. }), .. });
    let program = ["/built", "/srv/src/page.txt", "/srv/words.txt"];
    let (image, printed) = session.run(&content, Reaction::Restart, &program).await?;
    assert_eq!(printed, ["first\nwords\n", ""]);
    session.replace("src/page.txt", "first", "second")?;
    assert_eq!(session.run(&content, Reaction::Restart, &program).await?, (image, ["second\nwords\n".to_owned(), String::new()]));
    Ok(())
}

#[rstest]
#[case::copies_of_the_stages_it_needs("FROM scratch AS unused\nCOPY unused /\nFROM scratch\nCOPY --link go.mod go.su[m] /x/\nCOPY . /x/", &["/", "/go.mod", "/go.su[m]"])]
#[case::copy_from_a_stage_and_file_of_a_server("FROM scratch AS base\nFROM scratch\nCOPY --from=base /elsewhere /x/\nADD https://example.com/words.txt local.txt /x/", &["/local.txt"])]
#[case::arguments_with_a_value_and_without("FROM scratch\nARG PAGE=none\nARG TERMS\nCOPY docs/$PAGE.md docs/$TERMS/text.md /x/", &["/docs/page.md", "/docs/text.md"])]
#[case::expression("FROM scratch\nARG FILE=named.go\nCOPY ${FILE%.go} /x", &["/named"])]
#[case::parent_of_the_context("FROM scratch\nCOPY ../named /x", &["/named"])]
#[case::trigger_of_an_earlier_stage("FROM scratch AS base\nONBUILD COPY named /x\nFROM base", &["/named"])]
#[case::mount_in_quotes_beside_a_secret("FROM scratch\nRUN --mount=type=bind,\"source=named\",target=/x --mount=type=secret,id=beside true", &["/named"])]
#[case::mount_of_a_folder_in_brackets("FROM scratch\nRUN --mount=type=bind,source=app/[slug]/schema.json,target=/x true", &["/app/?slug?/schema.json"])]
#[case::copy_with_parents("FROM scratch\nCOPY --parents docs/./legal/*.md go.mod /x/", &["/docs/legal/*.md", "/go.mod"])]
#[case::copy_with_an_exception("FROM scratch\nCOPY --exclude=*.md docs/legal /x/", &["/docs/legal"])]
#[tokio::test]
async fn a_dockerfile_reads_what_buildkit_makes_of_its_copies_and_mounts(#[case] text: &str, #[case] expected: &[&str]) -> Outcome<()> {
    let (docker, home, readings) = (engine()?, TempDir::new()?, TempDir::new()?);
    fs_err::write(home.path().join("Dockerfile"), text)?;
    let dockerfile = Dockerfile { path: "Dockerfile".into(), variables: [("PAGE".parse()?, Variable::Argument("page".to_owned()))].into(), .. };
    let capture = capture(home.path(), &Image { content: Content::Dockerfile(dockerfile), .. }).await?;
    let evaluator = Evaluator { cache: Cache::new(readings.path().join("answers"), home.path().to_owned()), ..evaluator()? };
    let read = evaluator.paths(&docker, &docker.daemon().await?.platform, &Client::default(), "web", &capture).await?;
    assert_eq!(read, expected.iter().map(|&path| path.to_owned()).collect::<BTreeSet<_>>(), "{text}");
    Ok(())
}
