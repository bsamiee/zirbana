use core::{assert_matches, error::Error, str::FromStr};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::{io, path::Path};

use nonempty_collections::{NEVec, nev};
use oci_spec::image::{Digest, Platform};
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::{Application, BuildError, Capture, Content, Dockerfile, Ecosystem, EcosystemError, Image, WorkingTree, ecosystems::evaluation::Evaluation};
use zirbana_registry::{PinnedImage, RegistryError, platforms::parse};

use crate::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const SOURCE: &str = r#"echo '{"packageManager":"pnpm@12.23.0","scripts":{"build":"true"}}' > package.json
echo "{lockfileVersion: '9.0', importers: {.: {}}}" > pnpm-lock.yaml
echo 'serve()' > server.js"#;

type Change = fn(Application) -> Image;

fn platform(name: &str) -> Platform { parse(name).unwrap_or_default() }

fn one<K: FromStr + Ord>(name: &str, value: &str) -> BTreeMap<K, String> { name.parse().into_iter().map(|name| (name, value.to_owned())).collect() }

fn image(application: Application) -> Image { Image { content: Content::Application(application), platforms: nev![platform("linux/amd64"), platform("linux/arm64")], .. } }

async fn source(folder: &Path, committed: &str) -> io::Result<()> {
    fs_err::create_dir_all(folder)?;
    shell(folder, &[SOURCE, committed].join("\n"), &[]).await.map(drop)
}

async fn captured(folder: &Path, change: Change) -> Result<Capture, BuildError> {
    let application = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, .. };
    WorkingTree::read(folder, None).await?.capture(&change(application), async |_: Evaluation<'_>| Ok(Vec::new())).await
}

async fn digest(folder: &Path, change: Change) -> Result<Digest, BuildError> { Ok(captured(folder, change).await?.definition().digest()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn equal_inputs_name_one_build_in_every_checkout_and_parent_folder() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let [folder, checkout, nested] = ["folder", "checkout", "parent/apps/lone"].map(|name| home.path().join(name));
    for (place, commit) in [(&folder, ""), (&checkout, "git init -q; git add -A; git commit -qm own"), (&nested, "cd ../..; echo beside > notes.txt; git init -q; git add -A; git commit -qm parent")] {
        source(place, commit).await?;
    }
    let respelled: Change = |application| Image { platforms: nev![platform("linux/arm64/v8"), platform("linux/amd64"), platform("linux/arm64")], ..image(application) };
    let original = captured(&folder, image).await?;
    let first = original.definition().digest();
    let others = [digest(&folder, respelled).await?, digest(&checkout, image).await?, digest(&nested, image).await?];
    assert_eq!(others.each_ref(), [&first; 3], "platforms in another order and spelling, a checkout, and a folder of a larger one");
    let mut target = platform("linux/amd64/v1");
    target.set_os_version(Some("6.12".to_owned())).set_os_features(Some(vec!["fuse".to_owned()]));
    let mut extended = target.clone();
    extended.set_features(Some(vec!["avx".to_owned()]));
    let repeated = original.on(nev![extended.clone(), target.clone(), extended.clone()]);
    target.set_variant(None);
    extended.set_variant(None);
    let distinct = original.on(nev![target.clone(), extended.clone()]);
    assert_eq!(distinct.definition().platforms, nev![target, extended]);
    assert_eq!(repeated.definition().digest(), distinct.definition().digest());
    shell(&folder, "chmod +x server.js", &[]).await?;
    assert_ne!(digest(&folder, image).await?, first, "the mode of a file is an input");
    let site: Change = |_| Image { content: Content::Files { folder: "site".into(), from: None }, platforms: nev![platform("linux/amd64")], .. };
    shell(&folder, "mkdir site; echo first > site/index.html", &[]).await?;
    let served = digest(&folder, site).await?;
    shell(&folder, "echo elsewhere > notes.txt", &[]).await?;
    assert_eq!(digest(&folder, site).await?, served, "a file outside the folder that is built");
    shell(&folder, "echo other > site/index.html", &[]).await?;
    assert_ne!(digest(&folder, site).await?, served, "the content of a file is an input");
    Ok(())
}

#[tokio::test]
async fn each_input_beside_the_source_changes_the_name_of_the_image() -> Result<(), Box<dyn Error>> {
    let changes: [(&str, Change); 12] = [
        ("nothing", image),
        ("generated file", |application| Image { generated: one("zirbana/resources.js", "1"), ..image(application) }),
        ("label", |application| Image { labels: one("team", "maps"), ..image(application) }),
        ("platform", |application| Image { platforms: nev![platform("linux/amd64")], ..image(application) }),
        ("platform OS version", |application| {
            let mut target = platform("linux/amd64/v1");
            target.set_os_version(Some("6.12".to_owned()));
            Image { platforms: nev![target], ..image(application) }
        }),
        ("platform OS features", |application| {
            let mut target = platform("linux/amd64");
            target.set_os_features(Some(vec!["fuse".to_owned()]));
            Image { platforms: nev![target], ..image(application) }
        }),
        ("command", |application| image(Application { command: Some(nev!["true".to_owned()]), ..application })),
        ("argument", |application| image(Application { arguments: one("URL", "one"), ..application })),
        ("value of an argument", |application| image(Application { arguments: one("URL", "two"), ..application })),
        ("secret", |application| image(Application { secrets: "TOKEN".parse().into_iter().collect(), ..application })),
        ("cache", |application| image(Application { cache: vec!["dist".into()], ..application })),
        ("project of a cache", |application| image(Application { project: "other".to_owned(), cache: vec!["dist".into()], ..application })),
    ];
    let home = TempDir::new()?;
    source(home.path(), "").await?;
    let mut named = HashMap::new();
    for (input, change) in changes {
        assert_eq!(named.insert(digest(home.path(), change).await?, input), None, "`{input}` has the name of another build");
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
    source(home.path(), "echo 'FROM scratch' > Dockerfile").await?;
    let secret = "TOKEN".parse::<zirbana_build::VariableName>()?;
    let application = Application {
        project: "shop".to_owned(),
        ecosystem: Ecosystem::Node { folder: "./".into(), .. },
        arguments: BTreeMap::from([(secret.clone(), "private".to_owned())]),
        secrets: [secret.clone()].into(),
        ..
    };
    let image = Image { content: content(application), platforms: nev![platform("linux/amd64")], .. };
    let capture = WorkingTree::read(home.path(), None).await?.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await;
    assert_matches!(capture, Err(BuildError::Ecosystem(EcosystemError::PublicSecret { name })) if name == secret);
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
        let image = Image { content: content(application), platforms: nev![platform("linux/amd64")], .. };
        working.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await
    };
    let (plain, cached) = (capture(Vec::new()).await?, capture(vec!["target".into()]).await?);
    assert_eq!(plain.definition().tree, cached.definition().tree);
    assert_ne!(plain.definition().digest(), cached.definition().digest());
    Ok(())
}

#[rstest]
#[case::inferred_inputs(None)]
#[case::custom_command(Some(nev!["make".to_owned()]))]
#[tokio::test]
async fn a_root_application_reads_an_unrelated_members_sources_only_for_a_custom_command(#[case] command: Option<NEVec<String>>) -> Result<(), Box<dyn Error>> {
    const MEMBER: &str = r#"mkdir -p apps/web
echo '{"name":"web"}' > apps/web/package.json
echo "{lockfileVersion: '9.0', importers: {.: {}, apps/web: {}}}" > pnpm-lock.yaml"#;
    let home = TempDir::new()?;
    source(home.path(), MEMBER).await?;
    let custom = command.is_some();
    let image = image(Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into(), .. }, command, .. });
    let capture = async || {
        let working = WorkingTree::read(home.path(), None).await?;
        working.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await
    };
    let before = capture().await?;
    fs_err::write(home.path().join("apps/web/index.js"), "serve()")?;
    let after = capture().await?;
    assert_eq!(before.definition().tree != after.definition().tree, custom);
    Ok(())
}

#[test]
fn an_evaluation_is_kept_under_a_key_that_each_of_its_inputs_changes() -> Result<(), RegistryError> {
    let keys = [
        ("uv", "uv.lock", "1", "/repo", "list", false, "linux/amd64"),
        ("debian", "uv.lock", "1", "/repo", "list", false, "linux/amd64"),
        ("uv", "services/uv.lock", "1", "/repo", "list", false, "linux/amd64"),
        ("uv", "uv.lock", "2", "/repo", "list", false, "linux/amd64"),
        ("uv", "uv.lock", "1", "/repo/services", "list", false, "linux/amd64"),
        ("uv", "uv.lock", "1", "/repo", "export", false, "linux/amd64"),
        ("uv", "uv.lock", "1", "/repo", "list", true, "linux/amd64"),
        ("uv", "uv.lock", "1", "/repo", "list", false, "linux/arm64"),
    ]
    .map(|(image, path, text, folder, word, network, name)| {
        let image = &format!("{image}@sha256:{}", "0".repeat(64)).parse::<PinnedImage>()?;
        Ok::<_, RegistryError>(Evaluation { image, files: BTreeMap::from([(path, text.as_bytes())]), folder: folder.to_owned(), command: vec![word.to_owned()], network, .. }.key(&platform(name)))
    });
    let (count, distinct) = (keys.len(), keys.into_iter().collect::<Result<HashSet<_>, _>>()?);
    assert_eq!(distinct.len(), count, "{distinct:?}");
    Ok(())
}
