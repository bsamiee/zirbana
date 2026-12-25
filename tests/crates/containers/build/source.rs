use core::assert_matches;
use core::error::Error;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use fs_err::tokio::symlink;
use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_build::{Refusal, Snapshot, SourceError, WorkingTree};

use crate::{commit, git, git_command, git_output, wrote};

// --- [FIXTURES] ------------------------------------------------------------------------

const SUBMODULE_OBJECTS: &str = ".git/modules/apps/sub/objects";

async fn committed(folder: &Path) -> io::Result<()> {
    stream::iter([
        ("apps/web/index.js", "console.log('web')\n"),
        ("apps/web/package.json", "{\"name\":\"web\"}\n"),
        ("apps/api/main.py", "print('api')\n"),
        ("libs/x/lib.js", "export const x = 1\n"),
        ("root.txt", "root\n"),
        (".gitignore", "*.log\n"),
    ])
    .then(|(path, bytes)| wrote(folder, path, bytes.as_bytes()))
    .try_collect::<()>()
    .await?;
    commit(folder).await
}

async fn repository() -> io::Result<(TempDir, PathBuf)> {
    let home = TempDir::new()?;
    let checkout = home.path().join("repository");
    committed(&checkout).await?;
    Ok((home, checkout))
}

async fn selected(folder: &Path, tree: &str, paths: &[&str]) -> io::Result<String> {
    let scratch = TempDir::new()?;
    let command = || {
        let mut git = git_command(folder);
        git.env("GIT_INDEX_FILE", scratch.path().join("index")).env("GIT_ALTERNATE_OBJECT_DIRECTORIES", folder.join(SUBMODULE_OBJECTS));
        git
    };
    stream::iter(paths).then(async |path| git_output(command().args(["read-tree", &format!("--prefix={path}/"), &format!("{tree}:{path}")])).await.map(drop)).try_collect::<()>().await?;
    git_output(command().arg("write-tree")).await
}

async fn oracle(folder: &Path, paths: &[&str]) -> io::Result<String> {
    let copy = TempDir::new()?;
    let index = copy.path().join("index");
    fs_err::tokio::copy(folder.join(".git/index"), &index).await?;
    let command = || {
        let mut git = git_command(folder);
        git.env("GIT_INDEX_FILE", &index);
        git
    };
    git_output(command().args(["add", "-A", "--", "."])).await?;
    let whole = git_output(command().arg("write-tree")).await?;
    let whole = embedded(folder, whole).await?;
    match paths {
        [] => Ok(whole),
        paths => selected(folder, &whole, paths).await,
    }
}

async fn embedded(folder: &Path, tree: String) -> io::Result<String> {
    let (scratch, checkout) = (TempDir::new()?, folder.join("apps/sub"));
    if !fs_err::tokio::try_exists(checkout.join(".git")).await? {
        return Ok(tree);
    }
    let command = || {
        let mut git = git_command(folder);
        git.env("GIT_INDEX_FILE", scratch.path().join("index")).env("GIT_ALTERNATE_OBJECT_DIRECTORIES", folder.join(SUBMODULE_OBJECTS));
        git
    };
    let commit = git_output(command().args(["rev-parse", &format!("{tree}:apps/sub")])).await?;
    git_output(command().args(["read-tree", &tree])).await?;
    git_output(command().args(["rm", "-q", "--cached", "apps/sub"])).await?;
    git_output(command().args(["read-tree", "--prefix=apps/sub/", &commit])).await?;
    git_output(command().arg("write-tree")).await
}

async fn listed(repository: &Path, tree: &str) -> io::Result<Vec<String>> {
    let mut git = git_command(repository);
    git.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", repository.join(SUBMODULE_OBJECTS)).args(["ls-tree", "-r", tree]);
    Ok(git_output(&mut git).await?.lines().map(str::to_owned).collect())
}

fn scope(paths: &[&str]) -> Vec<PathBuf> { if paths.is_empty() { vec![PathBuf::new()] } else { paths.iter().map(PathBuf::from).collect() } }

async fn taken(folder: &Path, paths: &[&str]) -> Result<Snapshot, SourceError> { WorkingTree::read(folder).await?.scope(scope(paths).into_iter().collect()).await }

async fn index(folder: &Path) -> io::Result<Vec<u8>> { fs_err::tokio::read(folder.join(".git/index")).await }

async fn staged_and_on_disk(folder: &Path) -> io::Result<()> {
    wrote(folder, "apps/web/index.js", b"console.log('changed on disk')\n").await?;
    wrote(folder, "apps/web/new.js", b"untracked\n").await?;
    wrote(folder, "apps/web/debug.log", b"ignored\n").await?;
    wrote(folder, "apps/web/package.json", b"{\"name\":\"web\",\"staged\":true}\n").await?;
    git(folder, &["add", "apps/web/package.json"]).await?;
    wrote(folder, "apps/web/package.json", b"{\"name\":\"web\",\"staged\":false}\n").await?;
    wrote(folder, "root.txt", b"staged outside\n").await?;
    git(folder, &["add", "root.txt"]).await?;
    wrote(folder, "libs/x/lib.js", b"export const x = 2\n").await
}

async fn removed(folder: &Path) -> io::Result<()> {
    fs_err::tokio::remove_file(folder.join("apps/web/index.js")).await?;
    git(folder, &["rm", "-q", "--cached", "libs/x/lib.js"]).await?;
    fs_err::tokio::rename(folder.join("apps/api/main.py"), folder.join("apps/api/app.py")).await
}

async fn crlf_under_autocrlf(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "core.autocrlf", "true"]).await?;
    wrote(folder, "apps/web/index.js", b"one\r\ntwo\r\n").await?;
    wrote(folder, "apps/web/new.js", b"three\r\n").await
}

async fn crlf_under_text_auto(folder: &Path) -> io::Result<()> {
    wrote(folder, "apps/.gitattributes", b"* text=auto\n").await?;
    wrote(folder, "apps/web/index.js", b"one\r\ntwo\r\n").await?;
    wrote(folder, "apps/web/blob.bin", b"\0\r\n\x01").await
}

async fn clean_filter(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "filter.upper.clean", "tr a-z A-Z"]).await?;
    wrote(folder, ".gitattributes", b"*.up filter=upper\n").await?;
    wrote(folder, "apps/web/shout.up", b"quiet words\n").await
}

async fn intent_to_add(folder: &Path) -> io::Result<()> {
    wrote(folder, "apps/web/planned.js", b"planned\n").await?;
    git(folder, &["add", "--intent-to-add", "apps/web/planned.js"]).await.map(drop)
}

async fn sparse_index(folder: &Path) -> io::Result<()> {
    git(folder, &["sparse-checkout", "set", "--sparse-index", "apps/web"]).await?;
    wrote(folder, "apps/web/index.js", b"console.log('changed on disk')\n").await
}

async fn file_replaced_by_a_folder(folder: &Path) -> io::Result<()> {
    fs_err::tokio::remove_file(folder.join("apps/web/index.js")).await?;
    wrote(folder, "apps/web/index.js/main.js", b"console.log('inside')\n").await
}

async fn links(folder: &Path) -> io::Result<()> {
    symlink("../../root.txt", folder.join("apps/web/root")).await?;
    fs_err::tokio::remove_file(folder.join("apps/web/package.json")).await?;
    symlink("index.js", folder.join("apps/web/package.json")).await
}

async fn executable(folder: &Path) -> io::Result<()> {
    fs_err::tokio::set_permissions(folder.join("apps/web/index.js"), Permissions::from_mode(0o755)).await?;
    wrote(folder, "apps/web/run.sh", b"#!/bin/sh\n").await?;
    fs_err::tokio::set_permissions(folder.join("apps/web/run.sh"), Permissions::from_mode(0o755)).await
}

async fn executable_without_file_mode(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "core.fileMode", "false"]).await?;
    wrote(folder, "apps/web/index.js", b"console.log('changed')\n").await?;
    executable(folder).await
}

async fn link_without_symlinks(folder: &Path) -> io::Result<()> {
    symlink("../../root.txt", folder.join("apps/web/root")).await?;
    git(folder, &["add", "apps/web/root"]).await?;
    git(folder, &["commit", "-q", "-m", "link"]).await?;
    git(folder, &["config", "core.symlinks", "false"]).await?;
    fs_err::tokio::remove_file(folder.join("apps/web/root")).await?;
    wrote(folder, "apps/web/root", b"../../libs/x/lib.js").await
}

async fn submodule(folder: &Path) -> io::Result<()> {
    let origin = folder.join("../origin");
    committed(&origin).await?;
    let first = git(&origin, &["rev-parse", "HEAD"]).await?;
    wrote(&origin, "root.txt", b"second\n").await?;
    git(&origin, &["commit", "-q", "-am", "second"]).await?;
    git(folder, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "../origin", "apps/sub"]).await?;
    git(&folder.join("apps/sub"), &["checkout", "-q", &first]).await?;
    git(folder, &["commit", "-q", "-am", "submodule"]).await.map(drop)
}

async fn submodule_absent(folder: &Path) -> io::Result<()> {
    submodule(folder).await?;
    git(folder, &["submodule", "deinit", "-q", "-f", "apps/sub"]).await?;
    wrote(folder, "libs/x/lib.js", b"export const x = 83\n").await
}

async fn submodule_moved(folder: &Path) -> io::Result<()> {
    submodule(folder).await?;
    git(&folder.join("apps/sub"), &["checkout", "-q", "main"]).await.map(drop)
}

async fn submodule_staged(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    git(folder, &["add", "apps/sub"]).await.map(drop)
}

async fn submodule_moved_under_diff_ignore(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    git(folder, &["config", "diff.ignoreSubmodules", "all"]).await.map(drop)
}

async fn submodule_ignored_in_gitmodules(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    git(folder, &["config", "-f", ".gitmodules", "submodule.apps/sub.ignore", "all"]).await.map(drop)
}

async fn submodule_dirty(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    wrote(folder, "apps/sub/root.txt", b"uncommitted\n").await
}

async fn submodule_dirty_ignored_by_its_own_setting(folder: &Path) -> io::Result<()> {
    submodule_dirty(folder).await?;
    git(folder, &["config", "submodule.apps/sub.ignore", "dirty"]).await.map(drop)
}

async fn submodule_untracked(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    wrote(folder, "apps/sub/new.txt", b"untracked\n").await
}

async fn conflicted(folder: &Path, path: &str) -> io::Result<()> {
    git(folder, &["checkout", "-q", "-b", "other"]).await?;
    wrote(folder, path, b"other\n").await?;
    git(folder, &["commit", "-q", "-am", "other"]).await?;
    git(folder, &["checkout", "-q", "main"]).await?;
    wrote(folder, path, b"main\n").await?;
    git(folder, &["commit", "-q", "-am", "main"]).await?;
    let merged = git_command(folder).args(["merge", "-q", "other"]).stdout(Stdio::null()).status().await?;
    let unmerged = git(folder, &["diff", "--name-only", "--diff-filter=U"]).await?;
    assert_eq!((merged.code(), unmerged.as_str()), (Some(1), path), "Git must report the fixture's conflict on {path}");
    Ok(())
}

const LFS_POINTER: &[u8] = b"version https://git-lfs.github.com/spec/v1\noid sha256:0000000000000000000000000000000000000000000000000000000000000000\nsize 123\n";

async fn large_file_outside(folder: &Path) -> io::Result<()> {
    wrote(folder, ".gitattributes", b"*.bin filter=lfs diff=lfs merge=lfs -text\n").await?;
    wrote(folder, "data.bin", LFS_POINTER).await?;
    git(folder, &["add", ".gitattributes", "data.bin"]).await.map(drop)
}

async fn large_file_inside(folder: &Path) -> io::Result<()> {
    wrote(folder, ".gitattributes", b"*.bin filter=lfs diff=lfs merge=lfs -text\n").await?;
    wrote(folder, "apps/web/model.bin", LFS_POINTER).await
}

// --- [TREES] ---------------------------------------------------------------------------

#[rstest]
#[case::staged_and_on_disk(staged_and_on_disk, &["apps"])]
#[case::removed(removed, &["apps"])]
#[case::crlf_under_autocrlf(crlf_under_autocrlf, &["apps"])]
#[case::crlf_under_text_auto(crlf_under_text_auto, &["apps"])]
#[case::clean_filter(clean_filter, &["apps"])]
#[case::links(links, &["apps"])]
#[case::executable(executable, &["apps"])]
#[case::executable_without_file_mode(executable_without_file_mode, &["apps"])]
#[case::link_without_symlinks(link_without_symlinks, &["apps"])]
#[case::submodule_moved_under_diff_ignore(submodule_moved_under_diff_ignore, &["apps"])]
#[case::submodule_ignored_in_gitmodules(submodule_ignored_in_gitmodules, &[])]
#[case::large_file_outside(large_file_outside, &["apps"])]
#[case::two_paths(staged_and_on_disk, &["apps/web", "libs"])]
#[case::outside_a_submodule_with_no_checkout(submodule_absent, &["libs"])]
#[case::intent_to_add(intent_to_add, &["apps"])]
#[case::sparse_index(sparse_index, &["apps/web"])]
#[case::file_replaced_by_a_folder(file_replaced_by_a_folder, &["apps"])]
#[case::nothing_changed(async |_: &Path| Ok(()), &[])]
#[tokio::test]
async fn a_snapshot_is_the_tree_git_writes_from_a_copy_of_the_index(#[case] changed: impl AsyncFn(&Path) -> io::Result<()>, #[case] paths: &[&str]) -> Result<(), Box<dyn Error>> {
    let (_home, folder) = repository().await?;
    changed(&folder).await?;
    let (before, want) = (index(&folder).await?, oracle(&folder, paths).await?);
    let taken = taken(&folder, paths).await?;
    assert_eq!(listed(taken.repository(), &taken.tree().to_string()).await?, listed(&folder, &want).await?, "{paths:?} of the tree `git add -A` writes from a copied index");
    assert_eq!(taken.tree().to_string(), want);
    assert_eq!(index(&folder).await?, before, "the user's index is untouched");
    Ok(())
}

#[rstest]
#[case::staged(submodule_staged)]
#[case::on_disk(submodule_moved)]
#[tokio::test]
async fn a_snapshot_takes_a_moved_submodule_at_its_checked_out_commit(#[case] moved: impl AsyncFn(&Path) -> io::Result<()>) -> Result<(), Box<dyn Error>> {
    let (_home, folder) = repository().await?;
    moved(&folder).await?;
    let (before, expected) = (index(&folder).await?, oracle(&folder, &["apps"]).await?);
    let original = git(&folder, &["rev-parse", "HEAD:apps/sub"]).await?;
    let checked_out = git(&folder.join("apps/sub"), &["rev-parse", "HEAD"]).await?;
    assert_ne!(checked_out, original, "the submodule fixture moves the gitlink");
    let content = git(&folder.join("apps/sub"), &["rev-parse", "HEAD:"]).await?;
    assert_eq!(git(&folder, &["rev-parse", &format!("{expected}:apps/sub")]).await?, content, "Git holds the files of the checked out commit");
    assert_eq!(taken(&folder, &["apps"]).await?.tree().to_string(), expected, "the snapshot holds the submodule's files as Git writes them");
    assert_eq!(index(&folder).await?, before, "taking a moved gitlink preserves the checkout index");
    Ok(())
}

#[rstest]
#[case::large_file_untracked(large_file_inside, "apps/web/model.bin", Refusal::LfsPointer)]
#[case::conflict(async |folder: &Path| conflicted(folder, "apps/web/index.js").await, "apps/web/index.js", Refusal::Unmerged)]
#[case::nested_repository_without_a_commit(async |folder: &Path| git(folder, &["init", "-q", "apps/nest"]).await.map(drop), "apps/nest", Refusal::DirtySubmodule)]
#[case::submodule_dirty(submodule_dirty, "apps/sub", Refusal::DirtySubmodule)]
#[case::submodule_untracked(submodule_untracked, "apps/sub", Refusal::DirtySubmodule)]
#[case::submodule_dirty_ignored_by_its_own_setting(submodule_dirty_ignored_by_its_own_setting, "apps/sub", Refusal::DirtySubmodule)]
#[tokio::test]
async fn a_path_no_builder_can_take_is_refused_by_name(#[case] changed: impl AsyncFn(&Path) -> io::Result<()>, #[case] named: &str, #[case] reason: Refusal) -> Result<(), Box<dyn Error>> {
    let (_home, folder) = repository().await?;
    changed(&folder).await?;
    let before = index(&folder).await?;
    let taken = taken(&folder, &["apps"]).await;
    assert_matches!(
        &taken,
        Err(SourceError::Refused { paths }) if paths.iter().map(|(path, refusal)| (path.to_string(), *refusal)).eq([(named.to_owned(), reason)]),
        "`{named}` alone is refused, as {reason:?}"
    );
    assert_eq!(index(&folder).await?, before, "refusing {named} preserves the original index");
    Ok(())
}

#[tokio::test]
async fn each_path_a_build_cannot_have_is_named_in_one_answer() -> Result<(), Box<dyn Error>> {
    let (_home, folder) = repository().await?;
    submodule_dirty(&folder).await?;
    let refusals = async |paths: &[&str]| match taken(&folder, paths).await {
        Err(SourceError::Refused { paths }) => Ok(paths.into_iter().map(|(path, reason)| (path.to_string(), reason)).collect::<Vec<_>>()),
        other => Err(format!("{other:?}")),
    };
    let absent = ["apps/one", "apps/two"].map(|path| (path.to_owned(), Refusal::Absent));
    assert_eq!(refusals(&["apps/one", "apps/two", "libs"]).await?, absent);
    assert_eq!(refusals(&["../beside"]).await?, [("../beside".to_owned(), Refusal::Outside)]);
    assert_eq!(refusals(&["apps/sub/libs"]).await?, [("apps/sub".to_owned(), Refusal::DirtySubmodule)], "an input inside the refused path");
    Ok(())
}

// --- [FOLDERS] -------------------------------------------------------------------------

#[tokio::test]
async fn a_project_folder_named_like_a_pattern_is_taken_with_its_changes() -> Result<(), Box<dyn Error>> {
    let (_home, folder) = repository().await?;
    let project = folder.join("app[1]");
    wrote(&project, "main.js", b"new\n").await?;
    let want = git(&folder, &["rev-parse", &format!("{}:app[1]", oracle(&folder, &[]).await?)]).await?;
    assert_eq!(WorkingTree::read(&project).await?.tree().to_string(), want);
    Ok(())
}

#[tokio::test]
async fn a_folder_outside_git_is_taken_under_its_ignore_files() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let (folder, copy) = (home.path().join("folder"), home.path().join("copy"));
    stream::iter([&folder, &copy])
        .then(async |root| {
            stream::iter([("apps/web/index.js", "console.log('web')\n"), ("apps/web/debug.log", "ignored\n"), (".gitignore", "*.log\n"), ("root.txt", "root\n")])
                .then(|(path, bytes)| wrote(root, path, bytes.as_bytes()))
                .try_collect::<()>()
                .await?;
            Ok::<(), io::Error>(())
        })
        .try_collect::<()>()
        .await?;
    git(&copy, &["init", "-q"]).await?;
    git(&copy, &["add", "-A"]).await?;
    let want = git(&copy, &["write-tree"]).await?;
    let taken = taken(&folder, &[]).await?;
    assert_eq!(
        (taken.tree().to_string(), fs_err::tokio::try_exists(folder.join(".git")).await?),
        (want, false),
        "a folder that is no Git repository gives the tree `git add -A` writes and gains no `.git`"
    );
    Ok(())
}

async fn jujutsu(folder: &Path) -> io::Result<()> {
    let run = async |arguments: &[&str]| git_output(Command::new("jj").current_dir(folder).args(arguments).env("JJ_CONFIG", "/dev/null").stdin(Stdio::null())).await.map(drop);
    run(&["git", "init", "--colocate"]).await?;
    wrote(folder, "apps/web/new.js", b"in the working copy\n").await?;
    wrote(folder, "apps/web/debug.log", b"ignored\n").await
}

#[tokio::test]
async fn a_jujutsu_checkout_is_the_tree_git_writes_and_refuses_a_large_file_it_holds_as_a_pointer() -> Result<(), Box<dyn Error>> {
    let (_home, folder) = repository().await?;
    jujutsu(&folder).await?;
    let want = oracle(&folder, &["apps"]).await?;
    assert_eq!(taken(&folder, &["apps"]).await?.tree().to_string(), want);
    large_file_inside(&folder).await?;
    let refused = taken(&folder, &["apps"]).await;
    assert_matches!(&refused, Err(SourceError::Refused { paths }) if paths.iter().map(|(path, reason)| (path.to_string(), *reason)).eq([("apps/web/model.bin".to_owned(), Refusal::LfsPointer)]));
    assert!(taken(&folder, &["libs"]).await.is_ok(), "paths beside the pointer are taken");
    Ok(())
}

#[rstest]
#[case::named_paths(&["web"], &["apps/web"])]
#[case::the_whole_folder(&[], &["apps"])]
#[tokio::test]
async fn a_folder_below_a_repository_s_root_takes_its_paths_inside_that_repository(#[case] paths: &[&str], #[case] inside: &[&str]) -> Result<(), Box<dyn Error>> {
    let (_home, folder) = repository().await?;
    staged_and_on_disk(&folder).await?;
    let project = folder.join("apps");
    let refs = async || git(&folder, &["for-each-ref", "--format=%(objectname) %(refname)"]).await;
    let (want, before, held) = (oracle(&folder, inside).await?, index(&folder).await?, refs().await?);
    let working = WorkingTree::read(&project).await?;
    wrote(&project, "web/index.js", b"console.log('edit after capture')\n").await?;
    wrote(&project, "web/package.json", b"{\"name\":\"edit-after-capture\"}\n").await?;
    let manifest = working.manifests().await?.get("web/package.json").map(Vec::as_slice);
    assert_eq!(manifest, Some(b"{\"name\":\"web\",\"staged\":false}\n".as_slice()), "manifests are those captured, relative to the project");
    let source = working.scope(scope(paths).into_iter().collect()).await?;
    let want = git(&folder, &["rev-parse", &format!("{want}:apps")]).await?;
    assert_eq!(source.tree().to_string(), want, "the folder `apps` of a repository takes {paths:?} as {inside:?} of that repository's tree");
    let storage = source.repository().to_owned();
    drop((working, source));
    assert_eq!((index(&folder).await?, refs().await?), (before, held), "the capture leaves the checkout's index and refs alone");
    assert!(!fs_err::tokio::try_exists(storage).await?, "the last snapshot releases its temporary object store");
    Ok(())
}
