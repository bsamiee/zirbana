use core::error::Error;
use core::time::Duration;
use std::path::PathBuf;

use rstest::rstest;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_build::{Watcher, WorkingTree};

use crate::shell;

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_millis(200);

// --- [TYPES] ---------------------------------------------------------------------------

struct Followed {
    watcher: Watcher,
    tree: WorkingTree,
    root: PathBuf,
}

impl Followed {
    async fn start(repository: &TempDir) -> Result<Self, Box<dyn Error>> {
        const PROJECT: &str = r"mkdir -p apps/web apps/empty dist/schema cache; : > backend.ts; printf 'dist/\ncache/\n*.log\n' > .gitignore
for file in apps/web/index.ts apps/web/debug.log dist/kept.js dist/schema/orders.sql cache/bundle.js; do echo first > $file; done
git init --quiet ..; git add --all; git add --force dist/kept.js
git init --quiet apps/nested; echo first > apps/nested/main.ts; echo '*.log' > apps/nested/.gitignore";
        let root = fs_err::canonicalize(repository.path())?.join("shop");
        fs_err::create_dir(&root)?;
        shell(&root, PROJECT, &[]).await?;
        let mut followed = Self { watcher: Watcher::open(&root)?, tree: WorkingTree::read(&root, None).await?, root };
        followed.settle().await?;
        Ok(followed)
    }

    async fn settle(&mut self) -> Result<(), Box<dyn Error>> {
        while self.edited(QUIET).await?.is_some() {}
        Ok(())
    }

    async fn edited(&mut self, within: Duration) -> Result<Option<bool>, Box<dyn Error>> {
        if timeout(within, self.watcher.edited()).await.is_err() {
            return Ok(None);
        }
        let before = self.tree.tree();
        self.tree = WorkingTree::read(&self.root, Some(&self.tree)).await?;
        self.watcher.watch(&self.tree, [PathBuf::from("dist/schema")]);
        Ok(Some(self.tree.tree() != before))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::source("apps/web/index.ts", Some(true))]
#[case::first_file_of_an_empty_folder("apps/empty/main.ts", Some(true))]
#[case::tracked_file_below_an_ignored_folder("dist/kept.js", Some(true))]
#[case::file_of_a_nested_repository("apps/nested/main.ts", Some(true))]
#[case::ignored_file_under_a_name("dist/schema/orders.sql", Some(false))]
#[case::ignored_file_beside_sources("apps/web/debug.log", None)]
#[case::new_ignored_file_beside_sources("apps/web/start.log", None)]
#[case::new_file_a_nested_repository_ignores("apps/nested/start.log", None)]
#[case::file_of_an_ignored_folder("cache/bundle.js", None)]
#[tokio::test]
async fn an_edit_is_seen_where_a_capture_or_a_name_reads(#[case] file: &str, #[case] changes_the_capture: Option<bool>) -> Result<(), Box<dyn Error>> {
    let repository = TempDir::new()?;
    let mut followed = Followed::start(&repository).await?;
    fs_err::write(followed.root.join(file), "second")?;
    assert_eq!(followed.edited(changes_the_capture.map_or(QUIET, |_| LIMIT)).await?, changes_the_capture, "`{file}`");
    Ok(())
}

#[rstest]
#[case::new_folder("mkdir -p apps/new/deep", "apps/new/deep/main.ts")]
#[case::folder_replaced_by_an_identical_one("mv apps/web cache/web; cp -r cache/web apps/web", "apps/web/index.ts")]
#[case::rules_that_ignore_themselves("echo '*' > apps/empty/.gitignore", "apps/web/index.ts")]
#[tokio::test]
async fn a_change_that_moves_no_file_is_seen_and_so_is_an_edit_after_it(#[case] change: &str, #[case] file: &str) -> Result<(), Box<dyn Error>> {
    let repository = TempDir::new()?;
    let mut followed = Followed::start(&repository).await?;
    shell(&followed.root, change, &[]).await?;
    assert_eq!(followed.edited(LIMIT).await?, Some(false), "`{change}` adds no file to a capture and changes none");
    followed.settle().await?;
    fs_err::write(followed.root.join(file), "second")?;
    assert_eq!(followed.edited(LIMIT).await?, Some(true), "`{file}`");
    Ok(())
}
