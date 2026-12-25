use core::error::Error;
use std::collections::{BTreeMap, HashMap};
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use fs_err::os::unix::fs::symlink;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::Platform;
use tempfile::TempDir;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Application, BuildError, Content, Ecosystem, Image, ImageDefinition, WorkingTree};
use zirbana_registry::platforms::parse;

use crate::{commit, wrote};

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

type Change = fn(&Path, &mut Image) -> std::io::Result<()>;

fn platforms(names: &[&str]) -> NEVec<Platform> { NEVec::try_from_vec(names.iter().filter_map(|name| parse(name)).collect()).unwrap_or_else(|| nev![Platform::default()]) }

fn restated(image: &mut Image, change: impl FnOnce(&mut Application)) {
    if let Content::Application(application) = &mut image.content {
        change(application);
    }
}

async fn source(folder: &Path) -> std::io::Result<()> {
    wrote(folder, "package.json", br#"{"name":"lone","packageManager":"pnpm@12.23.0"}"#).await?;
    wrote(folder, "pnpm-lock.yaml", b"lockfileVersion: '9.0'\nimporters:\n  .: {}\n").await?;
    wrote(folder, "server.js", b"serve()\n").await
}

async fn defined(folder: &Path, change: Change) -> Outcome<ImageDefinition> {
    let snapshots = TempDir::new()?;
    let content = Content::Application(Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "./".into() }, .. });
    let mut image = Image { content, platforms: platforms(&["linux/amd64", "linux/arm64"]), .. };
    change(folder, &mut image)?;
    let capture = WorkingTree::read(snapshots.path(), folder).await?.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await?;
    Ok(capture.definition().clone())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn equal_inputs_name_one_build_in_every_checkout_commit_and_parent_folder() -> Outcome<()> {
    let home = TempDir::new()?;
    let [folder, checkout, parent] = ["folder", "checkout", "parent"].map(|name| home.path().join(name));
    let nested = parent.join("apps/lone");
    for place in [&folder, &checkout, &nested] {
        source(place).await?;
    }
    commit(&checkout).await?;
    commit(&parent).await?;
    let first = defined(&folder, |_, _| Ok(())).await?;
    let restated = serde_path_to_error::deserialize::<_, ImageDefinition>(&mut serde_json::Deserializer::from_slice(&serde_json::to_vec(&first)?))?;
    let reordered: Change = |_, image| {
        image.platforms = platforms(&["linux/arm64", "linux/amd64"]);
        Ok(())
    };
    let nested_first = defined(&nested, |_, _| Ok(())).await?;
    wrote(&parent, "notes.txt", b"beside the project\n").await?;
    commit(&parent).await?;
    let others = [restated, defined(&folder, reordered).await?, defined(&checkout, |_, _| Ok(())).await?, nested_first, defined(&nested, |_, _| Ok(())).await?];
    assert_eq!(others.map(|definition| definition.digest()), core::array::repeat(first.digest()));
    Ok(())
}

#[tokio::test]
async fn each_input_a_build_reads_changes_the_name_of_its_image() -> Outcome<()> {
    let changes: [(&str, Change); 14] = [
        ("nothing", |_, _| Ok(())),
        ("content", |folder, _| fs_err::write(folder.join("server.js"), "serve(2)\n")),
        ("mode", |folder, _| fs_err::set_permissions(folder.join("server.js"), Permissions::from_mode(0o755))),
        ("new file", |folder, _| fs_err::write(folder.join("new.js"), "")),
        ("path", |folder, _| fs_err::rename(folder.join("server.js"), folder.join("main.js"))),
        ("link", |folder, _| symlink("server.js", folder.join("link.js"))),
        ("generated file", |_, image| {
            image.generated = BTreeMap::from([("zirbana/resources.js".to_owned(), "1".to_owned())]);
            Ok(())
        }),
        ("label", |_, image| {
            image.labels = BTreeMap::from([("team".to_owned(), "maps".to_owned())]);
            Ok(())
        }),
        ("platform", |_, image| {
            image.platforms = platforms(&["linux/amd64"]);
            Ok(())
        }),
        ("command", |_, image| {
            restated(image, |stated| stated.command = Some(nev!["true".to_owned()]));
            Ok(())
        }),
        ("argument", |_, image| {
            restated(image, |stated| stated.arguments = BTreeMap::from([("URL".to_owned(), "one".to_owned())]));
            Ok(())
        }),
        ("value of an argument", |_, image| {
            restated(image, |stated| stated.arguments = BTreeMap::from([("URL".to_owned(), "two".to_owned())]));
            Ok(())
        }),
        ("secret", |_, image| {
            restated(image, |stated| stated.secrets = ["TOKEN".to_owned()].into());
            Ok(())
        }),
        ("cache", |_, image| {
            restated(image, |stated| stated.cache = vec!["dist".into()]);
            Ok(())
        }),
    ];
    let mut named = HashMap::new();
    for (input, change) in changes {
        let home = TempDir::new()?;
        source(home.path()).await?;
        let digest = defined(home.path(), change).await?.digest().to_string();
        assert_eq!(named.insert(digest, input), None, "`{input}` has the name of another build");
    }
    Ok(())
}

#[test]
fn an_evaluation_is_kept_under_a_key_that_each_of_its_inputs_changes() {
    let evaluation = |image, (path, text): (&'static str, &'static [u8]), folder: &str, word: &str| Evaluation {
        image,
        files: BTreeMap::from([(path, text)]),
        folder: folder.to_owned(),
        command: vec![word.to_owned()],
    };
    let [amd, arm] = ["linux/amd64", "linux/arm64"].map(|name| parse(name).unwrap_or_default());
    let keys = [
        evaluation("uv", ("uv.lock", b"1"), "/repo", "list").key(&amd),
        evaluation("uv", ("uv.lock", b"1"), "/repo", "list").key(&arm),
        evaluation("debian", ("uv.lock", b"1"), "/repo", "list").key(&amd),
        evaluation("uv", ("services/uv.lock", b"1"), "/repo", "list").key(&amd),
        evaluation("uv", ("uv.lock", b"2"), "/repo", "list").key(&amd),
        evaluation("uv", ("uv.lock", b"1"), "/repo/services", "list").key(&amd),
        evaluation("uv", ("uv.lock", b"1"), "/repo", "export").key(&amd),
    ];
    assert_eq!(keys.iter().collect::<std::collections::BTreeSet<_>>().len(), keys.len());
}
