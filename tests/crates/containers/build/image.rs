use core::{assert_matches, error::Error, str::FromStr};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::{Application, Build, BuildContext, BuildError, Capture, Content, Dockerfile, Ecosystem, EcosystemError, Evaluation, Files, Image, Offer, VariableError, VariableName, WorkingTree};
use zirbana_registry::{AuthConfig, Client, RegistryError, platforms::parse};

use crate::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const SOURCE: &str = r#"echo '{"packageManager":"pnpm@12.23.0","scripts":{"build":"true"}}' > package.json
echo "{lockfileVersion: '9.0', importers: {.: {}}}" > pnpm-lock.yaml
echo 'serve()' > server.js"#;

type Change = fn(Application) -> Image;

fn platform(name: &str) -> Platform { parse(name).unwrap_or_default() }

fn one<K: FromStr + Ord>(name: &str, value: &str) -> BTreeMap<K, String> { name.parse().into_iter().map(|name| (name, value.to_owned())).collect() }

const fn image(application: Application) -> Image { Image { content: Content::Application(application), .. } }

async fn source(folder: &Path, committed: &str) -> io::Result<()> {
    fs_err::create_dir_all(folder)?;
    shell(folder, &[SOURCE, committed].join("\n"), &[]).await.map(drop)
}

async fn captured(folder: &Path, change: impl Fn(Application) -> Image) -> Result<Capture, BuildError> {
    let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, .. };
    WorkingTree::read(folder, None).await?.capture(&change(application), async |_: Evaluation<'_>| Ok(Vec::new())).await
}

async fn digest(folder: &Path, change: Change) -> Result<Digest, BuildError> { Ok(captured(folder, change).await?.digest()) }

fn dockerfile(contexts: BTreeMap<String, BuildContext>) -> Image { Image { content: Content::Dockerfile(Dockerfile { path: "Dockerfile".into(), contexts, .. }), .. } }

fn site() -> Content { Content::Files { folder: "site".into(), from: None } }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn equal_inputs_name_one_build_in_every_checkout_and_parent_folder() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let [folder, checkout, nested] = ["folder", "checkout", "parent/apps/lone"].map(|name| home.path().join(name));
    for (place, commit) in [(&folder, ""), (&checkout, "git init -q; git add -A; git commit -qm own"), (&nested, "cd ../..; echo beside > notes.txt; git init -q; git add -A; git commit -qm parent")] {
        source(place, commit).await?;
    }
    let first = digest(&folder, image).await?;
    assert_eq!([digest(&checkout, image).await?, digest(&nested, image).await?], [first.clone(), first.clone()], "a checkout, and a folder of a larger one");
    shell(&folder, "chmod +x server.js", &[]).await?;
    assert_ne!(digest(&folder, image).await?, first, "the mode of a file is an input");
    let served: Change = |_| Image { content: site(), .. };
    shell(&folder, "mkdir site; echo first > site/index.html", &[]).await?;
    let before = digest(&folder, served).await?;
    shell(&folder, "echo elsewhere > notes.txt", &[]).await?;
    assert_eq!(digest(&folder, served).await?, before, "a file outside the folder that is built");
    shell(&folder, "echo other > site/index.html", &[]).await?;
    assert_ne!(digest(&folder, served).await?, before, "the content of a file is an input");
    Ok(())
}

#[tokio::test]
async fn an_image_has_a_name_for_its_capture_and_each_set_of_platforms() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    source(home.path(), "").await?;
    let (capture, repository) = (captured(home.path(), image).await?, "registry.example/shop".parse::<Reference>()?);
    let name = |platforms: NEVec<Platform>| capture.reference(&repository, &platforms, None).whole();
    let [amd64, arm64] = ["linux/amd64", "linux/arm64"].map(platform);
    let (mut windows, mut later) = (platform("windows/amd64"), platform("windows/amd64"));
    windows.set_os_version(Some("10.0.20348.1".to_owned()));
    later.set_os_version(Some("10.0.20348.1".to_owned())).set_os_features(Some(vec!["win32k".to_owned()]));

    assert_eq!(name(nev![amd64.clone()]), format!("registry.example/shop:{}-linux-amd64", capture.digest().digest()));
    let both = name(nev![amd64.clone(), arm64.clone()]);
    assert_eq!(name(nev![platform("linux/arm64/v8"), amd64.clone(), arm64.clone()]), both, "in another order and spelling");
    let sets = [nev![amd64.clone()], nev![arm64], nev![platform("linux/amd64/v3")], nev![windows.clone()], nev![later.clone()], nev![windows, later], nev![amd64, platform("linux/arm/v6")]];
    let names = sets.map(name).into_iter().chain([both]).collect::<BTreeSet<_>>();
    assert_eq!(names.len(), 8, "{names:?}");
    Ok(())
}

#[tokio::test]
async fn each_input_beside_the_source_changes_the_name_of_the_image() -> Result<(), Box<dyn Error>> {
    let changes: [(&str, Change); 6] = [
        ("nothing", image),
        ("generated file", |application| Image { generated: one("zirbana/resources.js", "1"), ..image(application) }),
        ("command", |application| image(Application { command: Some(nev!["true".to_owned()]), ..application })),
        ("secret", |application| image(Application { secrets: "TOKEN".parse().into_iter().collect(), ..application })),
        ("cache", |application| image(Application { cache: vec!["dist".into()], ..application })),
        ("project of a cache", |application| image(Application { project: "other".to_owned(), cache: vec!["dist".into()], ..application })),
    ];
    let home = TempDir::new()?;
    source(home.path(), "").await?;
    let working = WorkingTree::read(home.path(), None).await?;
    let mut named = HashMap::new();
    for (input, change) in changes {
        let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, .. };
        let capture = working.capture(&change(application), async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await?;
        assert_eq!(named.insert(capture.digest(), input), None, "`{input}` has the name of another build");
    }
    Ok(())
}

#[rstest]
#[case::application(Content::Application)]
#[case::built_files(|from| Content::Files { folder: "site".into(), from: Some(from) })]
#[case::dockerfile(|application: Application| Content::Dockerfile(Dockerfile { path: "Dockerfile".into(), arguments: application.arguments, secrets: application.secrets, .. }))]
#[tokio::test]
async fn a_mounted_secret_cannot_become_a_public_argument_of_a_capture(#[case] content: fn(Application) -> Content) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    fs_err::write(home.path().join("Dockerfile"), "FROM scratch")?;
    let secret = "TOKEN".parse::<VariableName>()?;
    let application = Application {
        project: "shop".to_owned(),
        ecosystem: Ecosystem::Node { folder: "./".into(), .. },
        arguments: BTreeMap::from([(secret.clone(), "private".to_owned())]),
        secrets: [secret.clone()].into(),
        ..
    };
    let image = Image { content: content(application), .. };
    let capture = WorkingTree::read(home.path(), None).await?.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await;
    assert_matches!(capture, Err(BuildError::Ecosystem(EcosystemError::Variable(VariableError::Public { name }))) if name == secret);
    Ok(())
}

#[rstest]
#[case::nobody_set_it(None, |failure: &VariableError| matches!(failure, VariableError::Unset { .. }))]
#[case::no_text(Some(vec![0xFE, 0xFF]), |failure: &VariableError| matches!(failure, VariableError::Encoding { .. }))]
#[tokio::test]
async fn a_secret_no_generated_step_can_read_is_refused_before_a_builder_is_asked(#[case] value: Option<Vec<u8>>, #[case] is_refusal: fn(&VariableError) -> bool) -> Result<(), Box<dyn Error>> {
    let (home, secret, registry) = (TempDir::new()?, "TOKEN".parse::<VariableName>()?, Client::new(AuthConfig::default()));
    source(home.path(), "").await?;
    let capture = captured(home.path(), |application| image(Application { secrets: [secret.clone()].into(), ..application })).await?;
    let secrets = value.into_iter().map(|value| (secret.clone(), value.into())).collect();
    let build = Build { builders: &[], registry: &registry, secrets: &secrets, .. };
    let refused = capture.files(&platform("linux/amd64"), Files::Stage, &build, tokio::io::sink()).await;
    assert_matches!(refused, Err(BuildError::Variable(failure)) if is_refusal(&failure));
    Ok(())
}

#[rstest]
#[case::cache(|application: Application| image(Application { cache: vec!["../x".into()], ..application }))]
#[case::generated_file(|application: Application| Image { generated: one("../x", ""), ..image(application) })]
#[tokio::test]
async fn a_path_a_build_writes_outside_the_repository_is_refused(#[case] change: Change) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    source(home.path(), "").await?;
    assert_matches!(captured(home.path(), change).await, Err(BuildError::Ecosystem(EcosystemError::Outside { path })) if path == Path::new("../x"));
    Ok(())
}

#[rstest]
#[case::its_own_command(Some(nev!["make".to_owned()]))]
#[case::the_build_of_uv(None)]
#[tokio::test]
async fn a_python_build_cache_changes_the_build_identity_without_changing_the_source(
    #[case] command: Option<NEVec<String>>,
    #[values(Content::Application, |from| Content::Files { folder: "site".into(), from: Some(from) })] content: fn(Application) -> Content,
) -> Result<(), Box<dyn Error>> {
    const PROJECT: &str = r#"echo '[project]' > pyproject.toml; echo 'package = [{ name = "shop", source = { editable = "." } }]' > uv.lock; echo 'serve()' > main.py"#;
    let home = TempDir::new()?;
    shell(home.path(), PROJECT, &[]).await?;
    let working = WorkingTree::read(home.path(), None).await?;
    let capture = async |cache| {
        let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Python { folder: "./".into() }, command: command.clone(), cache, .. };
        let image = Image { content: content(application), .. };
        working.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await
    };
    let (plain, cached) = (capture(Vec::new()).await?, capture(vec!["target".into()]).await?);
    assert_eq!(plain.context().tree(), cached.context().tree());
    assert_ne!(plain.digest(), cached.digest());
    Ok(())
}

#[rstest]
#[case::member_no_build_names(None, None, "apps/web/index.js", false)]
#[case::member_under_a_command_that_names_nothing(Some(nev!["make".to_owned()]), None, "apps/web/index.js", true)]
#[case::member_under_a_command_that_names_a_folder(Some(nev!["make".to_owned()]), Some("schemas"), "apps/web/index.js", false)]
#[case::named_folder_inside_a_member(None, Some("apps/web/schemas"), "apps/web/schemas/order.json", true)]
#[case::member_around_a_named_folder(None, Some("apps/web/schemas"), "apps/web/index.js", false)]
#[case::member_inside_a_named_folder(None, Some("apps"), "apps/web/index.js", true)]
#[tokio::test]
async fn a_build_reads_its_closure_and_the_folders_it_names_or_the_whole_project_for_a_command_that_names_none(
    #[case] command: Option<NEVec<String>>,
    #[case] input: Option<&str>,
    #[case] edited: &str,
    #[case] is_read: bool,
) -> Result<(), Box<dyn Error>> {
    const MEMBER: &str = r#"mkdir -p apps/web/schemas schemas
echo '{"name":"web"}' > apps/web/package.json
echo '{}' > apps/web/schemas/order.json
echo '{}' > schemas/order.json
echo "{lockfileVersion: '9.0', importers: {.: {}, apps/web: {}}}" > pnpm-lock.yaml"#;
    let home = TempDir::new()?;
    source(home.path(), MEMBER).await?;
    let inputs = input.map(|input| BTreeSet::from([PathBuf::from(input)]));
    let image = image(Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, command, inputs, .. });
    let capture = async || {
        let working = WorkingTree::read(home.path(), None).await?;
        working.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await
    };
    let before = capture().await?;
    fs_err::write(home.path().join(edited), "edited")?;
    let after = capture().await?;
    assert_eq!(before.context().tree() != after.context().tree(), is_read, "`{edited}`");
    Ok(())
}

// --- [CONTEXTS]

#[rstest]
#[case::folder("shared/word.txt", true)]
#[case::file_a_folder_ignores("shared/run.log", false)]
#[case::app("site/index.html", true)]
#[case::file_beside_them("notes.txt", false)]
#[tokio::test]
async fn a_dockerfile_is_named_by_the_files_its_contexts_hold(#[case] edited: &str, #[case] is_input: bool) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), "mkdir shared site; echo '*.log' > shared/.dockerignore; echo page > site/index.html; echo 'FROM scratch' > Dockerfile; echo '*' > .dockerignore", &[]).await?;
    let app = BuildContext::App { content: Box::new(site()), generated: BTreeMap::new() };
    let image = dockerfile([("shared".to_owned(), BuildContext::Folder("shared".into())), ("site".to_owned(), app)].into());
    let digest = async || Ok::<_, BuildError>(captured(home.path(), |_| image.clone()).await?.digest());
    let before = digest().await?;
    fs_err::write(home.path().join(edited), "edited")?;
    assert_eq!(digest().await? != before, is_input, "`{edited}`");
    Ok(())
}

#[tokio::test]
async fn a_context_takes_the_place_of_an_image_under_each_name_of_that_image() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), "mkdir shared; echo word > shared/word.txt; echo 'FROM scratch' > Dockerfile", &[]).await?;
    let mut digests = Vec::new();
    for name in ["node", "node:latest", "docker.io/library/node:latest", "node:24"] {
        let image = dockerfile([(name.to_owned(), BuildContext::Folder("shared".into()))].into());
        digests.push(captured(home.path(), |_| image.clone()).await?.digest());
    }
    let [short, tagged, whole, other] = digests.as_array::<4>().ok_or("four digests")?;
    assert_eq!([tagged, whole], [short; 2]);
    assert_ne!(other, short, "another tag is another image");
    Ok(())
}

// --- [BUILDERS]

#[rstest]
#[case::own_platform_before_emulation(false, "linux/arm64", &[("emulating", "linux/amd64", Some("linux/arm64")), ("own", "linux/arm64", None)], Some("own"))]
#[case::own_platform_before_cross_compiling(true, "linux/arm64", &[("crossing", "linux/amd64", None), ("own", "linux/arm64", None)], Some("own"))]
#[case::first_that_cross_compiles(true, "linux/arm64", &[("first", "linux/amd64", None), ("emulating", "linux/amd64", Some("linux/arm64"))], Some("first"))]
#[case::emulation_where_nothing_else_runs_it(false, "linux/arm64", &[("other", "linux/amd64", None), ("emulating", "linux/amd64", Some("linux/arm64"))], Some("emulating"))]
#[case::newer_generation_of_the_own_processor(false, "linux/amd64/v3", &[("emulating", "linux/arm64", Some("linux/amd64/v3")), ("own", "linux/amd64", Some("linux/amd64/v3"))], Some("own"))]
#[case::nobody(false, "windows/amd64", &[("linux", "linux/amd64", Some("linux/arm64"))], None)]
#[tokio::test]
async fn a_platform_goes_to_the_builder_that_runs_it_best(
    #[case] cross_compiles: bool,
    #[case] wanted: &str,
    #[case] builders: &[(&str, &str, Option<&str>)],
    #[case] selected: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    shell(home.path(), "mkdir site; echo page > site/index.html; echo 'FROM scratch' > Dockerfile", &[]).await?;
    let image = if cross_compiles { Image { content: site(), .. } } else { dockerfile(BTreeMap::new()) };
    let capture = captured(home.path(), |_| image.clone()).await?;
    let offers = builders.iter().map(|&(name, native, emulated)| (name, [Offer { native: platform(native), emulated: emulated.into_iter().map(platform).collect() }])).collect::<Vec<_>>();
    assert_eq!(capture.select(&platform(wanted), offers.iter().map(|(name, offers)| (*name, offers.as_slice()))), selected);
    Ok(())
}

// --- [SOURCES]

#[rstest]
#[case::base_image_an_argument_names("ARG BASE\nFROM $BASE\n", Some("$BASE"))]
#[case::image_by_digest_in_the_default_of_an_argument("ARG BASE=node@sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\nFROM $BASE\n", None)]
#[case::file_from_a_server("FROM scratch\nADD https://example.com/words.txt /\n", Some("https://example.com/words.txt"))]
#[expect(clippy::literal_string_with_formatting_args, reason = "the braces are an argument of the Dockerfile")]
#[case::image_the_default_in_a_reference_names("ARG BASE\nFROM ${BASE:-scratch}\n", None)]
#[case::image_of_a_platform("ARG BASE=words:$TARGETARCH\nFROM $BASE\n", Some("words:$TARGETARCH"))]
#[case::stage_no_other_reads("FROM $BASE AS unused\nFROM scratch\n", None)]
#[case::image_by_digest("FROM node@sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n", None)]
#[case::line_after_the_directives("# note=1\n# syntax=$SYNTAX\nFROM scratch\n", None)]
#[case::frontend_of_somebody_else("# syntax=example.org/frontend\nFROM scratch\n", Some("example.org/frontend"))]
#[expect(clippy::literal_string_with_formatting_args, reason = "the braces are an argument of the Dockerfile")]
#[case::default_of_a_platform("ARG TARGETARCH\nFROM words:${TARGETARCH:-amd64}\n", Some("words:${TARGETARCH:-amd64}"))]
#[expect(clippy::literal_string_with_formatting_args, reason = "the braces are an argument of the Dockerfile")]
#[case::other_expression("ARG BASE=words\nFROM ${BASE:+scratch}\n", Some("${BASE:+scratch}"))]
#[case::escaped_argument("ARG BASE=words\nFROM \\$BASE\n", Some("\\words"))]
#[expect(clippy::literal_string_with_formatting_args, reason = "the braces are an argument of the Dockerfile")]
#[case::second_argument_of_a_line("ARG TAG=1 BASE=words\nARG BASE\nFROM ${BASE:-scratch}\n", Some("$BASE"))]
#[case::argument_of_words_that_no_stage_reads("ARG TITLE=\"my app\"\nFROM scratch\n", None)]
#[expect(clippy::literal_string_with_formatting_args, reason = "the braces are an argument of the Dockerfile")]
#[case::argument_stated_again_without_a_value("ARG BASE=words:$TARGETARCH\nARG BASE\nFROM ${BASE:-scratch}\n", Some("words:$TARGETARCH"))]
#[case::mount_with_options_in_capitals("FROM scratch\nRUN --mount=\"FROM=$WORDS\",TARGET=/x true\n", Some("$WORDS"))]
#[case::trigger_of_an_earlier_stage("FROM scratch AS base\nONBUILD COPY --from=words /x /x\nFROM base\n", Some("ONBUILD"))]
#[case::image_a_context_replaces("FROM words AS shared\nFROM shared\nCOPY --from=shared:latest /x /x\n", None)]
#[tokio::test]
async fn a_plan_without_a_builder_says_which_input_only_a_builder_can_resolve(#[case] text: &str, #[case] unresolved: Option<&str>) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    fs_err::write(home.path().join("Dockerfile"), text)?;
    let capture = captured(home.path(), |_| dockerfile([("shared".to_owned(), BuildContext::Folder("./".into()))].into())).await?;
    let answer = match capture.sources(&nev![platform("linux/amd64")], &Build { builders: &[], registry: &Client::new(AuthConfig::default()), .. }).await {
        Err(BuildError::Unresolved { input }) => Err(input),
        Err(failure) => return Err(failure.into()),
        Ok(sources) => Ok(sources.is_empty()),
    };
    assert_eq!(answer, unresolved.map_or(Ok(true), |input| Err(input.to_owned())));
    Ok(())
}

#[tokio::test]
async fn a_frontend_or_a_stage_that_cannot_exist_is_refused_by_name() -> Result<(), Box<dyn Error>> {
    let (home, registry) = (TempDir::new()?, Client::new(AuthConfig::default()));
    let sources = async |text: &str, target: Option<&str>| {
        fs_err::write(home.path().join("Dockerfile"), text)?;
        let image = Image { content: Content::Dockerfile(Dockerfile { path: "Dockerfile".into(), target: target.map(str::to_owned), .. }), .. };
        captured(home.path(), |_| image.clone()).await?.sources(&nev![platform("linux/amd64")], &Build { builders: &[], registry: &registry, .. }).await
    };
    assert_matches!(sources("# syntax=$SYNTAX\nFROM scratch\n", None).await, Err(BuildError::Registry(RegistryError::Reference { image, .. })) if image == "$SYNTAX");
    assert_matches!(sources("FROM scratch AS build\n", Some("server")).await, Err(BuildError::Ecosystem(EcosystemError::Malformed { source, .. })) if source.to_string().contains("server"));
    Ok(())
}
