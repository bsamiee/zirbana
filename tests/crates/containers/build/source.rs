use core::time::Duration;
use core::{assert_matches, error::Error};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, path::PathBuf};

use nonempty_collections::nev;
use oci_spec::image::{Arch, Os};
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::sleep;
use zirbana_build::{BuildError, Content, Dockerfile, Edit, Image, Refusal, SourceError, WorkingTree, ecosystems::evaluation::Evaluation};
use zirbana_registry::platforms;

use crate::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const REPOSITORY: &str = "mkdir -p apps/api apps/web libs/x
echo api > apps/api/main.py; echo web > apps/web/index.js; echo {} > apps/web/package.json; echo lib > libs/x/lib.js; echo root > root.txt; echo '*.log' > .gitignore
git init -qb main; git add -A; git commit -qm first";

const EDITS: &str = "echo changed > apps/web/index.js; echo new > apps/web/new.js; echo ignored > apps/web/debug.log
echo staged > root.txt; echo staged > apps/web/package.json; git add root.txt apps/web/package.json; echo disk > apps/web/package.json
git mv apps/api/main.py apps/api/app.py; git rm -q --cached libs/x/lib.js; echo late > libs/late.js; git add -N libs/late.js";

const KINDS: &str = "chmod +x apps/api/main.py; ln -s ../../root.txt apps/web/root; ln -sf index.js apps/web/package.json
rm -r .gitignore root.txt libs; echo file > libs; mkdir root.txt; echo inner > root.txt/inner";

const CONVERSIONS: &str = r"git config core.autocrlf true; git config filter.upper.clean 'tr a-z A-Z'; printf '*.js -text\n*.up filter=upper\n' > apps/.gitattributes
printf 'kept\r\n' > apps/web/index.js; printf 'turned\r\n' > root.txt; printf '\0\r\n' > blob.bin; echo quiet > apps/web/shout.up";

const PLAIN_FILES: &str = "ln -s root.txt link; echo tool > tool.sh; chmod +x tool.sh; git add -A; git commit -qm kinds
git config core.fileMode false; git config core.symlinks false; rm link; printf libs/x/lib.js > link
chmod -x tool.sh; echo changed > tool.sh; echo new > new.sh; chmod +x new.sh root.txt";

const POINTER: &str = r"echo '*.bin filter=lfs' > .gitattributes
printf 'version https://git-lfs.github.com/spec/v1\noid sha256:%064d\nsize 123\n' 0 > apps/web/model.bin; git add .gitattributes";

const POINTER_IN_THE_INDEX: &str = "git add -A; git commit -qm large; cp apps/web/model.bin .git/pointer
git config filter.lfs.clean 'cat > /dev/null; cat .git/pointer'; echo content > apps/web/model.bin; touch -d '1 hour ago' apps/web/model.bin; git add -A";

const TEXT_IN_A_LARGE_FILE: &str = r"echo '*.bin filter=lfs text' > .gitattributes
printf 'content\r\n' > apps/web/model.bin; touch -d '1 hour ago' apps/web/model.bin; git add -A";

const FETCHED: &str = "cp apps/web/model.bin .git/pointer; git config filter.lfs.clean 'cat > /dev/null; cat .git/pointer'; git add -A; git commit -qm large";

const SUBMODULE: &str = "for name in leaf origin; do git init -qb main ../$name; echo first > ../$name/file.txt; git -C ../$name add -A; git -C ../$name commit -qm first; done
git -C ../origin submodule --quiet add ../leaf leaf; git -C ../origin commit -qm leaf
git submodule --quiet add ../origin apps/sub; git submodule --quiet update --init --recursive; git commit -qm submodule
echo second > apps/sub/file.txt; git -C apps/sub commit -qam second";

const DIVERGED: &str = "git checkout -qb other; echo other > apps/web/index.js; git commit -qam other
git checkout -q main; echo main > apps/web/index.js; git commit -qam main";

const JUJUTSU: &str = "rm -r .git; jj git init --no-colocate";

const CHECKSUMS: &str = "find . -path ./.jj -prune -o -type f -exec cksum {} + | sort";

const GIT_TREE: &str = r#"project=$1 paths=$2
cp -a . ../added; cd ../added; [ -d .git ] || git init -q
export GIT_ALTERNATE_OBJECT_DIRECTORIES=$(find "$PWD/.git" -name objects | paste -sd: -)
git -c filter.lfs.clean=cat add -A
while link=$(git ls-files -s | grep ^160000); do
  set -- $link
  git update-index --force-remove $4; git read-tree --prefix=$4/ $2
done
git ls-tree -r "$(git write-tree):$project" $paths"#;

async fn checkout(changes: &[&str]) -> io::Result<(TempDir, PathBuf)> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::create_dir(&folder)?;
    shell(&folder, &[REPOSITORY, &changes.join("\n")].join("\n"), &[]).await?;
    Ok((home, folder))
}

async fn captured_paths(working: &WorkingTree, paths: &[&str]) -> Result<String, SourceError> {
    let snapshot = working.scope(paths.iter().map(PathBuf::from).collect()).await?;
    Ok(shell(snapshot.repository(), r#"git ls-tree -r "$1""#, &[&snapshot.tree().to_string()]).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::staged_and_on_disk(&[EDITS], "", &[""])]
#[case::other_kinds_of_file(&[KINDS], "", &[""])]
#[case::converted_content(&[CONVERSIONS], "", &[""])]
#[case::a_file_system_without_modes_and_links(&[PLAIN_FILES], "", &[""])]
#[case::a_sparse_index(&["git sparse-checkout set --sparse-index apps/web; echo changed > apps/web/index.js"], "", &[""])]
#[case::the_content_of_a_large_file(&[POINTER, POINTER_IN_THE_INDEX], "", &["apps/web", "libs/x"])]
#[case::a_submodule_moved_where_settings_hide_it(&[SUBMODULE, "git config diff.ignoreSubmodules all"], "apps", &["sub"])]
#[case::a_submodule_gitmodules_holds_in_place(&[SUBMODULE, "git config -f .gitmodules submodule.apps/sub.ignore all"], "", &[""])]
#[case::a_project_folder_named_like_a_pattern(&["mkdir 'app[1]'; echo new > 'app[1]/main.js'"], "app[1]", &[""])]
#[case::a_folder_outside_git(&["rm -r .git; echo ignored > debug.log"], "", &[""])]
#[case::a_jujutsu_workspace(&["echo ignored > apps/web/debug.log", JUJUTSU], "apps", &["web"])]
#[tokio::test]
async fn a_snapshot_is_what_git_adds_in_a_copy_and_the_checkout_stays_as_it_was(#[case] changes: &[&str], #[case] project: &str, #[case] paths: &[&str]) -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(changes).await?;
    let (held, added) = (shell(&folder, CHECKSUMS, &[]).await?, shell(&folder, GIT_TREE, &[project, &paths.join(" ")]).await?);
    let working = WorkingTree::read(&folder.join(project), None).await?;
    assert_eq!(shell(&folder, CHECKSUMS, &[]).await?, held, "the files of the checkout and of its repository");
    shell(&folder, "rm -r apps", &[]).await?;
    assert_eq!(captured_paths(&working, paths).await?, added, "{paths:?} of `{project}`, whatever changes after the reading");
    Ok(())
}

#[rstest]
#[case::files(
    &[],
    "echo other > apps/web/index.js; echo new > apps/web/new.js; rm apps/api/main.py; chmod +x apps/web/package.json",
    &[("web/index.js", Edit::Modified), ("web/new.js", Edit::Created), ("api/main.py", Edit::Removed), ("web/package.json", Edit::Modified)]
)]
#[case::file_of_the_same_size_and_time(&[], "touch -r apps/web/index.js time; echo abc > apps/web/index.js; touch -r time apps/web/index.js", &[("web/index.js", Edit::Modified)])]
#[case::folder_in_place_of_a_file(
    &[],
    "rm apps/web/index.js; mkdir apps/web/index.js; echo new > apps/web/index.js/main.js",
    &[("web/index.js", Edit::Removed), ("web/index.js/main.js", Edit::Created)]
)]
#[case::commit_of_what_was_captured(&["echo new > apps/web/new.js"], "git add -A; git commit -qm second", &[])]
#[case::other_branch(&[DIVERGED], "git checkout -q other", &[("web/index.js", Edit::Modified)])]
#[case::folder_that_ignores_itself(&["mkdir apps/cache; echo new > apps/cache/new.txt"], "echo '*' > apps/cache/.gitignore", &[("cache/new.txt", Edit::Removed)])]
#[case::attributes(&[r"printf 'new\r\n' > apps/web/new.txt"], "echo '*.txt text' > apps/.gitattributes", &[(".gitattributes", Edit::Created), ("web/new.txt", Edit::Modified)])]
#[case::attributes_above_the_project(&[r"printf 'new\r\n' > apps/web/new.txt"], "echo '*.txt text' > .gitattributes", &[("web/new.txt", Edit::Modified)])]
#[case::content_of_a_large_file(&[POINTER, FETCHED], "echo content > apps/web/model.bin; touch -d '1 hour ago' apps/web/model.bin; git add -A", &[("web/model.bin", Edit::Created)])]
#[case::large_text_file_touched_alone(&[POINTER, POINTER_IN_THE_INDEX, TEXT_IN_A_LARGE_FILE], "touch apps/web/model.bin", &[])]
#[case::commit_in_a_submodule(&[SUBMODULE], "echo third > apps/sub/file.txt; git -C apps/sub commit -qam third", &[("sub/file.txt", Edit::Modified)])]
#[case::folder_outside_git(&["rm -r .git"], "echo other > apps/web/index.js", &[("web/index.js", Edit::Modified)])]
#[case::jujutsu_workspace(&[JUJUTSU], "echo other > apps/web/index.js", &[("web/index.js", Edit::Modified)])]
#[tokio::test]
async fn a_later_capture_is_what_a_first_one_reads_and_names_each_edit(#[case] changes: &[&str], #[case] edit: &str, #[case] edits: &[(&str, Edit)]) -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(changes).await?;
    let project = folder.join("apps");
    let earlier = WorkingTree::read(&project, None).await?;
    shell(&folder, edit, &[]).await?;
    let later = WorkingTree::read(&project, Some(&earlier)).await?;
    let first = WorkingTree::read(&project, None).await?;
    assert_eq!((later.tree(), later.paths().collect::<BTreeSet<_>>()), (first.tree(), first.paths().collect()), "after `{edit}`");
    let edits = edits.iter().map(|&(path, change)| (PathBuf::from(path), change)).collect::<BTreeMap<_, _>>();
    assert_eq!([later.changes(&earlier).await?, first.changes(&earlier).await?], [edits.clone(), edits], "in the objects of the earlier capture and in others, after `{edit}`");
    Ok(())
}

#[tokio::test]
async fn a_later_capture_reads_the_edited_file_alone() -> Result<(), Box<dyn Error>> {
    let (home, folder) = checkout(&[r#"echo '*.js filter=seen' > .gitattributes; echo new > apps/web/new.js
git config filter.seen.clean "cat; echo read >> '$PWD/../reads'""#])
    .await?;
    let reads = || fs_err::read_to_string(home.path().join("reads")).map(|reads| reads.lines().count());
    sleep(Duration::from_secs(3)).await;
    let earlier = WorkingTree::read(&folder, None).await?;
    let before = reads()?;
    shell(&folder, "echo other > apps/web/index.js", &[]).await?;
    let later = WorkingTree::read(&folder, Some(&earlier)).await?;
    assert_eq!((later.changes(&earlier).await?, reads()?), (BTreeMap::from([("apps/web/index.js".into(), Edit::Modified)]), before + 1));
    Ok(())
}

#[tokio::test]
async fn a_handoff_preserves_the_reviewed_tree_and_refuses_only_the_unavailable_inputs() -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(&[POINTER]).await?;
    let working = WorkingTree::read(&folder.join("apps"), None).await?;
    let (archive, bytes) = working.archive().await?;
    let staged = archive.materialize(bytes).await?;
    let restored = WorkingTree::read(staged.path(), None).await?;
    let selected = || [PathBuf::from("api")].into();
    assert_eq!(restored.scope(selected()).await?.tree(), working.scope(selected()).await?.tree());
    let api = WorkingTree::read(&staged.path().join("api"), None).await?;
    let original = WorkingTree::read(&folder.join("apps/api"), None).await?;
    assert_eq!(api.scope([PathBuf::new()].into()).await?.tree(), original.tree());
    assert_matches!(
        WorkingTree::read(&staged.path().join("web"), None).await?.scope([PathBuf::from("model.bin")].into()).await,
        Err(SourceError::Refused { paths }) if paths.len().get() == 1 && paths.first().0.as_slice() == b"model.bin" && paths.first().1 == Refusal::LfsPointer
    );
    assert_eq!(restored.tree(), working.tree());
    Ok(())
}

#[tokio::test]
async fn a_dockerfile_can_exclude_every_unavailable_file_in_its_context_after_handoff() -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(&[POINTER, "mkdir assets; mv apps/web/model.bin assets; echo 'FROM scratch' > Dockerfile; echo '*.bin' > Dockerfile.dockerignore"]).await?;
    let image = Image { content: Content::Dockerfile(Dockerfile { path: "Dockerfile".into(), context: Some("assets".into()), .. }), platforms: nev![platforms::new(Os::Linux, Arch::Amd64, None)], .. };
    let capture = async |tree: &WorkingTree| tree.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await;
    let working = WorkingTree::read(&folder, None).await?;
    let (archive, bytes) = working.archive().await?;
    let staged = archive.materialize(bytes).await?;
    let restored = WorkingTree::read(staged.path(), None).await?;
    assert_eq!(capture(&working).await?.definition().digest(), capture(&restored).await?.definition().digest());
    Ok(())
}

#[rstest]
#[case::committed("echo dirty > apps/sub/new.txt", "sub/leaf/*.txt")]
#[case::added("git -C apps/sub submodule --quiet add \"$PWD/../leaf\" added", "sub/added/file.txt")]
#[case::uninitialized("git -C apps/sub submodule --quiet deinit -f leaf; echo dirty > apps/sub/new.txt", "**/asset.txt")]
#[case::separator_in_class("git -C apps/sub submodule --quiet deinit -f leaf; echo dirty > apps/sub/new.txt", "sub/leaf[^x]file.txt")]
#[tokio::test]
async fn a_dockerfile_reincluding_a_file_in_a_dirty_submodule_refuses_its_capture_across_handoff(#[case] edit: &str, #[case] include: &str) -> Result<(), Box<dyn Error>> {
    let rules = format!(
        r"printf 'FROM scratch\nCOPY . /app\n' > apps/Pick; cp apps/Pick apps/Skip
printf 'sub\n!{include}\nsub/leaf/?.txt\n' > apps/Pick.dockerignore
printf 'sub/**\n!sub/leaf\nsub/leaf/**\n!*.txt\n!api/main.py\n' > apps/Skip.dockerignore"
    );
    let (_home, folder) = checkout(&[SUBMODULE, edit, &rules]).await?;
    let working = WorkingTree::read(&folder, None).await?;
    let (archive, bytes) = working.archive().await?;
    let staged = archive.materialize(bytes).await?;
    let restored = WorkingTree::read(&staged.path().join("apps"), None).await?;
    let capture = async |tree: &WorkingTree, path: &str| {
        let image = Image { content: Content::Dockerfile(Dockerfile { path: path.into(), .. }), platforms: nev![platforms::new(Os::Linux, Arch::Amd64, None)], .. };
        tree.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await
    };
    for (tree, recipe, refused) in [(&working, "apps/Pick", "apps/sub"), (&restored, "Pick", "sub")] {
        assert_matches!(
            capture(tree, recipe).await,
            Err(BuildError::Source(SourceError::Refused { paths }))
                if paths.len().get() == 1 && paths.first().0.as_slice() == refused.as_bytes() && paths.first().1 == Refusal::DirtySubmodule
        );
    }
    assert_eq!(capture(&working, "apps/Skip").await?.definition().tree, capture(&restored, "Skip").await?.definition().tree);
    Ok(())
}

#[rstest]
#[case::large_file(&[POINTER], &[""], &[("web/model.bin", Refusal::LfsPointer)])]
#[case::large_file_by_a_rule_not_added(&[POINTER, "git rm -q --cached .gitattributes"], &[""], &[("web/model.bin", Refusal::LfsPointer)])]
#[case::large_file_by_a_rule_on_disk_alone(&[POINTER, "cp .gitattributes ..; : > .gitattributes; git add .gitattributes; mv ../.gitattributes ."], &[""], &[("web/model.bin", Refusal::LfsPointer)])]
#[case::large_file_in_jujutsu(&[POINTER, JUJUTSU], &[""], &[("web/model.bin", Refusal::LfsPointer)])]
#[case::unfetched_large_file(
    &[POINTER, "git update-index --add --cacheinfo 100644,$(git hash-object apps/web/model.bin),apps/web/model.bin; git update-index --skip-worktree apps/web/model.bin"],
    &["web"],
    &[("web/model.bin", Refusal::Unfetched)]
)]
#[case::conflict(&[DIVERGED, "! git merge -q other"], &[""], &[("web/index.js", Refusal::Unmerged)])]
#[case::conflict_in_jujutsu(&[DIVERGED, "jj git init --colocate; jj new main other"], &[""], &[("web/index.js", Refusal::Unmerged)])]
#[case::submodule_with_an_edit_its_setting_hides(
    &[SUBMODULE, "echo third > apps/sub/file.txt; git config submodule.apps/sub.ignore dirty"],
    &[""],
    &[("sub", Refusal::DirtySubmodule)]
)]
#[case::folder_inside_a_submodule_with_a_new_file(&[SUBMODULE, "echo new > apps/sub/new.txt"], &["sub/leaf"], &[("sub", Refusal::DirtySubmodule)])]
#[case::submodule_with_no_checkout(&[SUBMODULE, "git submodule --quiet deinit -f apps/sub"], &[""], &[("sub", Refusal::Uninitialized)])]
#[case::repository_without_a_commit(&["git init -q apps/nest"], &[""], &[("nest", Refusal::DirtySubmodule)])]
#[case::new_folder_closed_to_its_reader(&["mkdir apps/shut; echo new > apps/shut/new.txt; chmod a-r apps/shut"], &[""], &[("shut", Refusal::Unreadable)])]
#[case::each_ignored_or_absent_path(&["echo ignored > apps/web/debug.log"], &["", "web/debug.log", "web/none"], &[("web/debug.log", Refusal::Absent), ("web/none", Refusal::Absent)])]
#[case::folder_beside_the_project(&[], &["../libs"], &[("../libs", Refusal::Absent)])]
#[tokio::test]
async fn paths_no_builder_can_take_are_refused_by_name_and_those_beside_them_are_taken(
    #[case] changes: &[&str],
    #[case] asked: &[&str],
    #[case] refusals: &[(&str, Refusal)],
) -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(changes).await?;
    let working = WorkingTree::read(&folder.join("apps"), None).await?;
    shell(&folder, "chmod -R u+rwX .", &[]).await?;
    let refused = match captured_paths(&working, asked).await {
        Err(SourceError::Refused { paths }) => paths.into_iter().map(|(path, reason)| (path.to_string(), reason)).collect::<Vec<_>>(),
        other => return Err(format!("{other:?}").into()),
    };
    assert_eq!(refused, refusals.iter().map(|&(path, reason)| (path.to_owned(), reason)).collect::<Vec<_>>());
    assert_eq!(captured_paths(&working, &["api"]).await?.lines().count(), 1, "the file of `api`, beside {refusals:?}");
    Ok(())
}
