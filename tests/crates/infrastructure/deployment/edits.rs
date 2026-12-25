use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use rstest::rstest;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_deployment::development::edits::Edits;

// --- [VALUES] --------------------------------------------------------------------------

const RESTING: Duration = Duration::from_secs(1);

const WITHIN: Duration = Duration::from_secs(30);

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::source("apps/web/index.ts", WITHIN, true)]
#[case::first_file_of_an_empty_folder("apps/empty/main.ts", WITHIN, true)]
#[case::file_of_a_new_folder("apps/new/deep/main.ts", WITHIN, true)]
#[case::definition("backend.ts", WITHIN, true)]
#[case::schema_an_ignore_rule_names("dist/schema/orders.sql", WITHIN, true)]
#[case::output_an_ignore_rule_names("dist/bundle.js", RESTING, false)]
#[case::log_an_ignore_rule_names("apps/web/debug.log", RESTING, false)]
#[tokio::test]
async fn an_edit_counts_once_where_a_start_reads_the_file(#[case] file: &str, #[case] within: Duration, #[case] is_read: bool, #[values(false, true)] is_versioned: bool) -> io::Result<()> {
    let home = TempDir::new()?;
    let root = fs_err::canonicalize(home.path())?;
    let first = [("backend.ts", ""), (".gitignore", "dist/\n*.log\n"), ("apps/web/index.ts", "first"), ("dist/schema/orders.sql", "first")];
    ["apps/web", "apps/empty", "dist/schema"].into_iter().try_for_each(|folder| fs_err::create_dir_all(root.join(folder)))?;
    first.into_iter().try_for_each(|(path, text)| fs_err::write(root.join(path), text))?;
    let versioned = is_versioned.then(|| Command::new("git").args(["init", "--quiet"]).arg(&root).status()).transpose()?;
    assert!(versioned.is_none_or(|made| made.success()), "{versioned:?}");
    let applied = BTreeMap::from([(PathBuf::from("dist/schema"), Arc::new(BTreeMap::from([(PathBuf::from("orders.sql"), b"first".to_vec())])))]);

    let mut edits = Edits::open(&root).await.ok_or(io::ErrorKind::Unsupported)?;
    let seen = {
        let mut next = pin!(edits.next(&applied));
        assert!(timeout(RESTING, &mut next).await.is_err(), "nothing was written yet");
        let written = root.join(file);
        written.parent().map(fs_err::create_dir_all).transpose()?;
        fs_err::write(&written, "sec")?;
        fs_err::write(&written, "second")?;
        timeout(within, next).await.is_ok()
    };
    let again = timeout(RESTING, edits.next(&applied)).await.is_ok();
    assert_eq!((seen, again), (is_read, false), "`{file}`");
    Ok(())
}
