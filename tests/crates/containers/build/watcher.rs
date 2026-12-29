use core::error::Error;
use core::time::Duration;
use std::path::PathBuf;

use rstest::rstest;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_build::{Watcher, WorkingTree};

use crate::shell;

// --- [VALUES] --------------------------------------------------------------------------

const RESTING: Duration = Duration::from_secs(1);

// --- [FIXTURES] ------------------------------------------------------------------------

struct Followed {
    watcher: Watcher,
    tree: WorkingTree,
    root: PathBuf,
}

impl Followed {
    async fn start(home: &TempDir) -> Result<Self, Box<dyn Error>> {
        let root = fs_err::canonicalize(home.path())?;
        let first = [
            ("backend.ts", ""),
            (".gitignore", "dist/\ncache/\n*.log\n"),
            ("apps/web/index.ts", "first"),
            ("dist/kept.js", "first"),
            ("dist/schema/orders.sql", "first"),
            ("cache/bundle.js", "first"),
        ];
        ["apps/web", "apps/empty", "dist/schema", "cache"].into_iter().try_for_each(|folder| fs_err::create_dir_all(root.join(folder)))?;
        first.into_iter().try_for_each(|(path, text)| fs_err::write(root.join(path), text))?;
        shell(&root, "git init --quiet && git add --all && git add --force dist/kept.js", &[]).await?;
        let mut followed = Self { watcher: Watcher::open(&root)?, tree: WorkingTree::read(&root, None).await?, root };
        let (_, is_changed) = followed.rest().await?;
        assert!(!is_changed, "nothing was written yet");
        Ok(followed)
    }

    async fn rest(&mut self) -> Result<(bool, bool), Box<dyn Error>> {
        let (mut is_edited, before) = (false, self.tree.tree());
        while timeout(RESTING, self.watcher.edited()).await.is_ok() {
            self.tree = WorkingTree::read(&self.root, Some(&self.tree)).await?;
            self.watcher.watch(&self.tree, [PathBuf::from("dist/schema")]);
            is_edited = true;
        }
        Ok((is_edited, self.tree.tree() != before))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::source("apps/web/index.ts", (true, true))]
#[case::first_file_of_an_empty_folder("apps/empty/main.ts", (true, true))]
#[case::file_of_a_new_folder("apps/new/deep/main.ts", (true, true))]
#[case::tracked_file_below_an_ignored_folder("dist/kept.js", (true, true))]
#[case::ignored_file_under_a_name("dist/schema/orders.sql", (true, false))]
#[case::ignored_file_beside_sources("apps/web/debug.log", (true, false))]
#[case::ignored_folder("cache/bundle.js", (false, false))]
#[tokio::test]
async fn an_edit_is_seen_where_a_capture_or_a_name_reads_and_then_comes_to_rest(#[case] file: &str, #[case] want: (bool, bool)) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let mut followed = Followed::start(&home).await?;
    let written = followed.root.join(file);
    written.parent().map(fs_err::create_dir_all).transpose()?;
    ["sec", "second"].into_iter().try_for_each(|text| fs_err::write(&written, text))?;
    assert_eq!(followed.rest().await?, want, "`{file}`");
    Ok(())
}

#[tokio::test]
async fn an_edit_is_seen_in_a_folder_that_an_identical_one_replaced() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let mut followed = Followed::start(&home).await?;
    let (web, before) = (followed.root.join("apps/web"), followed.tree.tree());
    fs_err::rename(&web, followed.root.join("cache/web"))?;
    fs_err::create_dir(&web)?;
    fs_err::write(web.join("index.ts"), "first")?;
    let (is_seen, _) = followed.rest().await?;
    assert_eq!((is_seen, followed.tree.tree()), (true, before), "the same files in a new folder");
    fs_err::write(web.join("index.ts"), "second")?;
    assert_eq!(followed.rest().await?, (true, true));
    Ok(())
}
