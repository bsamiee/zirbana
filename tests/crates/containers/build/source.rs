use core::time::Duration;
use core::{assert_matches, error::Error};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, path::PathBuf};

use nonempty_collections::nev;
use rstest::rstest;
use serde_json::Deserializer;
use tempfile::TempDir;
use tokio::time::sleep;
use zirbana_build::{ArchivedTree, BuildError, Capture, Content, Dockerfile, Ecosystem, Edit, Image, Refusal, SourceError, WorkingTree};

use crate::{shell, unasked};

// --- [VALUES] --------------------------------------------------------------------------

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

const UNCOMMITTED: &str = "echo third > apps/sub/file.txt; echo new > apps/sub/leaf/new.txt; echo ignored > apps/sub/web.log; echo '*.log' > apps/sub/.gitignore
git init -q apps/nest; echo first > apps/nest/main.js; echo '*.js' > apps/nest/.gitignore; echo kept > apps/nest/kept.txt
git config diff.ignoreSubmodules all; git config -f .gitmodules submodule.apps/sub.ignore all";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn captured_paths(working: &WorkingTree, paths: &[&str]) -> Result<String, SourceError> {
    let snapshot = working.scope(paths.iter().map(PathBuf::from).collect()).await?;
    Ok(shell(snapshot.repository(), r#"git ls-tree -r "$1""#, &[&snapshot.tree().to_string()]).await?)
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn checkout(changes: &[&str]) -> io::Result<(TempDir, PathBuf)> {
    const REPOSITORY: &str = "mkdir -p apps/api apps/web libs/x
echo api > apps/api/main.py; echo web > apps/web/index.js; echo {} > apps/web/package.json; echo lib > libs/x/lib.js; echo root > root.txt; echo '*.log' > .gitignore
git init -qb main; git add -A; git commit -qm first";
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::create_dir(&folder)?;
    shell(&folder, &[REPOSITORY, &changes.join("\n")].join("\n"), &[]).await?;
    Ok((home, folder))
}

async fn handed_over(working: &WorkingTree) -> Result<TempDir, Box<dyn Error>> {
    let archive = serde_json::to_vec(&working.archive().await?)?;
    let received = serde_path_to_error::deserialize::<_, ArchivedTree>(&mut Deserializer::from_slice(&archive))?;
    Ok(received.materialize().await?)
}

async fn captured_context(working: &WorkingTree, dockerfile: Dockerfile, generated: BTreeMap<String, String>) -> Result<Capture, BuildError> {
    let image = Image { content: Content::Dockerfile(dockerfile), generated, .. };
    working.capture(&image, unasked).await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CAPTURES]

#[rstest]
#[case::staged_and_on_disk(&[EDITS], "", &[""])]
#[case::other_kinds_of_file(&[KINDS], "", &[""])]
#[case::converted_content(&[CONVERSIONS], "", &[""])]
#[case::a_file_system_without_modes_and_links(&[PLAIN_FILES], "", &[""])]
#[case::a_sparse_index(&["git sparse-checkout set --sparse-index apps/web; echo changed > apps/web/index.js"], "", &[""])]
#[case::the_content_of_a_large_file(&[POINTER, POINTER_IN_THE_INDEX], "", &["apps/web", "libs/x"])]
#[case::uncommitted_work_in_nested_repositories_whose_settings_hide_it(&[SUBMODULE, UNCOMMITTED], "apps", &["nest", "sub"])]
#[case::a_project_folder_named_like_a_pattern(&["mkdir 'app[1]'; echo new > 'app[1]/main.js'"], "app[1]", &[""])]
#[case::a_folder_outside_git(&["rm -r .git; echo ignored > debug.log"], "", &[""])]
#[case::a_jujutsu_workspace(&["echo ignored > apps/web/debug.log", JUJUTSU], "apps", &["web"])]
#[tokio::test]
async fn a_snapshot_is_what_git_adds_in_a_copy_and_the_checkout_stays_as_it_was(#[case] changes: &[&str], #[case] project: &str, #[case] paths: &[&str]) -> Result<(), Box<dyn Error>> {
    const CHECKSUMS: &str = "find . -path ./.jj -prune -o -type f -exec cksum {} + | sort";
    const GIT_TREE: &str = r#"cp -a . ../added; cd ../added; [ -d .git ] || git init -q
git ls-files -s | grep ^160000 | cut -f 2 | xargs -r git update-index --force-remove
find . -mindepth 2 -name .git -prune -exec rm -rf {} +
git -c filter.lfs.clean=cat add -A
git ls-tree -r "$(git write-tree):$1" $2"#;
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
#[case::submodules(
    &[SUBMODULE],
    "echo third > apps/sub/file.txt; git -C apps/sub commit -qam third; echo new > apps/sub/leaf/new.txt",
    &[("sub/file.txt", Edit::Modified), ("sub/leaf/new.txt", Edit::Created)]
)]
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
    assert_eq!([later.changes(&earlier), first.changes(&earlier)], [edits.clone(), edits], "from the earlier capture and from the start, after `{edit}`");
    Ok(())
}

#[tokio::test]
async fn a_later_capture_reads_the_edited_file_alone() -> Result<(), Box<dyn Error>> {
    let (home, folder) = checkout(&[r#"echo '*.js filter=seen' > .gitattributes; echo new > apps/web/new.js
git config filter.seen.clean "cat; echo read >> '$PWD/../reads'""#])
    .await?;
    let reads = || fs_err::read_to_string(home.path().join("reads")).map(|reads| reads.lines().count());
    sleep(Duration::from_millis(2_100)).await;
    let earlier = WorkingTree::read(&folder, None).await?;
    let before = reads()?;
    shell(&folder, "echo other > apps/web/index.js", &[]).await?;
    let later = WorkingTree::read(&folder, Some(&earlier)).await?;
    assert_eq!((later.changes(&earlier), reads()?), (BTreeMap::from([("apps/web/index.js".into(), Edit::Modified)]), before + 1));
    Ok(())
}

// --- [CHECKOUTS]

#[tokio::test]
async fn a_checkout_holds_what_a_compiler_reads_and_its_tree_refuses_what_could_not_be_written() -> Result<(), Box<dyn Error>> {
    const LOSE_AN_OBJECT: &str = "object=$(git rev-parse :apps/web/index.js); rm -f .git/objects/$(echo $object | cut -c 1-2)/$(echo $object | cut -c 3-)";
    let (_home, folder) = checkout(&["ln -s ../../root.txt apps/web/root"]).await?;
    let working = WorkingTree::read(&folder, None).await?;
    let api = captured_paths(&working, &["apps/api"]).await?;
    shell(&folder, LOSE_AN_OBJECT, &[]).await?;
    let (readable, view) = working.checkout(vec![Ecosystem::Node { folder: "apps/web".into(), .. }]).await?;
    let written = ["apps/web/package.json", "apps/web/root", "root.txt", "apps/web/index.js", "apps/api/main.py"].into_iter().filter(|path| fs_err::exists(view.path().join(path)).unwrap_or_default());
    assert_eq!(written.collect::<Vec<_>>(), ["apps/web/package.json", "apps/web/root", "root.txt"], "without the file that lost its content and the one no Node compiler reads");
    assert_matches!(captured_paths(&readable, &["apps/web"]).await, Err(SourceError::Refused { paths }) if paths == nev![("apps/web/index.js".into(), Refusal::Unreadable)]);
    assert_eq!(captured_paths(&readable, &["apps/api"]).await?, api);
    Ok(())
}

#[tokio::test]
async fn a_checkout_for_a_member_holds_the_lockfile_above_it() -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(&["echo > uv.lock"]).await?;
    let (_, view) = WorkingTree::read(&folder, None).await?.checkout(vec![Ecosystem::Python { folder: "apps/api".into() }]).await?;
    assert!(fs_err::exists(view.path().join("uv.lock"))?, "its packages decide which reader the app gets");
    Ok(())
}

#[tokio::test]
async fn a_handoff_preserves_the_reviewed_tree_and_refuses_only_the_unavailable_inputs() -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(&[POINTER]).await?;
    let working = WorkingTree::read(&folder.join("apps"), None).await?;
    let staged = handed_over(&working).await?;
    let restored = WorkingTree::read(staged.path(), None).await?;
    let selected = || [PathBuf::from("api")].into();
    assert_eq!(restored.scope(selected()).await?.tree(), working.scope(selected()).await?.tree());
    let api = WorkingTree::read(&staged.path().join("api"), None).await?;
    let original = WorkingTree::read(&folder.join("apps/api"), None).await?;
    assert_eq!(api.scope([PathBuf::new()].into()).await?.tree(), original.tree());
    assert_matches!(
        WorkingTree::read(&staged.path().join("web"), None).await?.scope([PathBuf::from("model.bin")].into()).await,
        Err(SourceError::Refused { paths }) if paths == nev![("model.bin".into(), Refusal::LfsPointer)]
    );
    assert_eq!(restored.tree(), working.tree());
    Ok(())
}

// --- [DOCKERFILE_CONTEXTS]

#[tokio::test]
async fn a_context_holds_what_the_patterns_of_docker_leave_in_it() -> Result<(), Box<dyn Error>> {
    const FILES: &str = "mkdir -p build context/docs/deep context/sub/temp context/tempa; echo 'FROM scratch' > build/Dockerfile; cd context
for file in a.md docs/a.md docs/deep/a.md 'docs/[x].txt' sub/temp/c temp tempa/b; do echo text > \"$file\"; done";
    const PATTERNS: [(&str, &str); 15] = [
        ("docs", "sub/temp/c temp tempa/b a.md"),
        ("*.md", "docs/a.md docs/deep/a.md docs/[x].txt sub/temp/c temp tempa/b"),
        ("*/a.md", "a.md docs/deep/a.md docs/[x].txt sub/temp/c temp tempa/b"),
        ("**/a.md", "docs/[x].txt sub/temp/c temp tempa/b"),
        ("docs/**", "a.md sub/temp/c temp tempa/b"),
        ("temp?", "a.md docs/a.md docs/deep/a.md docs/[x].txt sub/temp/c temp"),
        ("temp**", "a.md docs/a.md docs/deep/a.md docs/[x].txt sub/temp/c"),
        ("**temp", "a.md docs/a.md docs/deep/a.md docs/[x].txt tempa/b"),
        ("docs\n!docs/deep/*.md", "a.md docs/deep/a.md sub/temp/c temp tempa/b"),
        ("!a.md\n*.md", "docs/a.md docs/deep/a.md docs/[x].txt sub/temp/c temp tempa/b"),
        ("docs/[[-^]x].txt", "a.md docs/a.md docs/deep/a.md sub/temp/c temp tempa/b"),
        ("docs/\\[[^a-w]\\].txt", "a.md docs/a.md docs/deep/a.md sub/temp/c temp tempa/b"),
        ("/docs/../temp", "a.md docs/a.md docs/deep/a.md docs/[x].txt sub/temp/c tempa/b"),
        ("*e????????????????????????????????", "a.md docs/a.md docs/deep/a.md docs/[x].txt sub/temp/c temp tempa/b"),
        ("\u{feff}# temp\n\n  !temp  \n#sub\nsub", "a.md docs/a.md docs/deep/a.md docs/[x].txt temp tempa/b"),
    ];
    let home = TempDir::new()?;
    shell(home.path(), FILES, &[]).await?;
    let working = WorkingTree::read(home.path(), None).await?;
    let store = working.scope([PathBuf::new()].into()).await?;
    let capture = async |patterns: &str| {
        let dockerfile = Dockerfile { path: "build/Dockerfile".into(), context: Some("context".into()), .. };
        captured_context(&working, dockerfile, BTreeMap::from([("context/.dockerignore".to_owned(), patterns.to_owned())])).await
    };
    for (patterns, files) in PATTERNS {
        let tree = capture(patterns).await?.context().tree().to_string();
        let listing = shell(store.repository(), r#"git ls-tree -r --name-only "$1""#, &[&tree]).await?;
        assert_eq!(listing.lines().filter(|file| *file != ".dockerignore").collect::<BTreeSet<_>>(), files.split(' ').collect(), "`{patterns}`");
    }
    for malformed in ["docs/[", "docs/[]", "docs/[z-a]", "docs\\", "!"] {
        assert_matches!(capture(malformed).await, Err(BuildError::Source(SourceError::Ignore { pattern, .. })) if pattern == malformed);
    }
    Ok(())
}

#[tokio::test]
async fn a_dockerfile_can_exclude_every_unavailable_file_in_its_context_after_handoff() -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(&[POINTER, "mkdir assets; mv apps/web/model.bin assets; echo 'FROM scratch' > Dockerfile; echo '*.bin' > Dockerfile.dockerignore"]).await?;
    let working = WorkingTree::read(&folder, None).await?;
    let staged = handed_over(&working).await?;
    let restored = WorkingTree::read(staged.path(), None).await?;
    let capture = async |tree: &WorkingTree| captured_context(tree, Dockerfile { path: "Dockerfile".into(), context: Some("assets".into()), .. }, BTreeMap::new()).await;
    assert_eq!(capture(&working).await?.digest(), capture(&restored).await?.digest());
    Ok(())
}

#[rstest]
#[case::by_its_folder("sub/leaf/*.txt")]
#[case::at_any_depth("**/asset.txt")]
#[case::by_a_class_that_holds_the_separator("sub/leaf[^x]file.txt")]
#[tokio::test]
async fn a_dockerfile_reincluding_a_file_of_a_submodule_without_a_checkout_refuses_its_capture_across_handoff(#[case] include: &str) -> Result<(), Box<dyn Error>> {
    let rules = format!(
        r"printf 'FROM scratch\nCOPY . /app\n' > apps/Pick; cp apps/Pick apps/Skip
printf 'sub\n!{include}\nsub/leaf/?.txt\n' > apps/Pick.dockerignore
printf 'sub/**\n!sub/leaf\nsub/leaf/**\n!*.txt\n!api/main.py\n' > apps/Skip.dockerignore"
    );
    let (_home, folder) = checkout(&[SUBMODULE, "git -C apps/sub submodule --quiet deinit -f leaf", &rules]).await?;
    let working = WorkingTree::read(&folder, None).await?;
    let staged = handed_over(&working).await?;
    let restored = WorkingTree::read(&staged.path().join("apps"), None).await?;
    let capture = async |tree: &WorkingTree, path: &str| captured_context(tree, Dockerfile { path: path.into(), .. }, BTreeMap::new()).await;
    for (tree, recipe, submodule) in [(&working, "apps/Pick", "apps/sub/leaf"), (&restored, "Pick", "sub/leaf")] {
        assert_matches!(capture(tree, recipe).await, Err(BuildError::Source(SourceError::Refused { paths })) if paths == nev![(submodule.into(), Refusal::Uninitialized)]);
    }
    assert_eq!(capture(&working, "apps/Skip").await?.context().tree(), capture(&restored, "Skip").await?.context().tree());
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::recipe_nobody_wrote(Dockerfile { path: "apps/absent".into(), .. }, "apps/absent", Refusal::Absent)]
#[case::recipe_that_is_a_folder(Dockerfile { path: "apps/web".into(), .. }, "apps/web", Refusal::NotFile)]
#[case::context_nobody_has(Dockerfile { path: "root.txt".into(), context: Some("absent".into()), .. }, "absent", Refusal::Absent)]
#[case::context_that_is_a_file(Dockerfile { path: "root.txt".into(), context: Some("root.txt".into()), .. }, "root.txt", Refusal::NotDirectory)]
#[tokio::test]
async fn a_dockerfile_without_its_recipe_or_its_context_is_refused_at_their_path(#[case] dockerfile: Dockerfile, #[case] path: &str, #[case] reason: Refusal) -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(&[]).await?;
    let refused = captured_context(&WorkingTree::read(&folder, None).await?, dockerfile, BTreeMap::new()).await;
    assert_matches!(refused, Err(BuildError::Source(SourceError::Refused { paths })) if paths == nev![(path.into(), reason)]);
    Ok(())
}

#[rstest]
#[case::large_file_by_a_rule_on_disk_alone(&[POINTER, "cp .gitattributes ..; : > .gitattributes; git add .gitattributes; mv ../.gitattributes ."], &[""], &[("web/model.bin", Refusal::LfsPointer)])]
#[case::large_file_in_jujutsu(&[POINTER, JUJUTSU], &[""], &[("web/model.bin", Refusal::LfsPointer)])]
#[case::unfetched_large_file(
    &[POINTER, "git update-index --add --cacheinfo 100644,$(git hash-object apps/web/model.bin),apps/web/model.bin; git update-index --skip-worktree apps/web/model.bin; rm apps/web/model.bin"],
    &["web"],
    &[("web/model.bin", Refusal::Unfetched)]
)]
#[case::conflict(&[DIVERGED, "! git merge -q other"], &[""], &[("web/index.js", Refusal::Unmerged)])]
#[case::conflict_in_jujutsu(&[DIVERGED, "jj git init --colocate; jj new main other"], &[""], &[("web/index.js", Refusal::Unmerged)])]
#[case::submodule_with_no_checkout(&[SUBMODULE, "git submodule --quiet deinit -f apps/sub"], &[""], &[("sub", Refusal::Uninitialized)])]
#[case::submodule_with_no_checkout_inside_another(&[SUBMODULE, "git -C apps/sub submodule --quiet deinit -f leaf"], &["sub"], &[("sub/leaf", Refusal::Uninitialized)])]
#[case::new_folder_closed_to_its_reader(&["mkdir apps/shut; echo new > apps/shut/new.txt; chmod a-r apps/shut"], &[""], &[("shut", Refusal::UnreadableFolder)])]
#[case::closed_folder_named_like_the_one_around_it(
    &["mkdir apps/apps; echo new > apps/apps/new.txt; chmod a-r apps/apps; git rm -q --cached apps/api/main.py"],
    &[""],
    &[("apps", Refusal::UnreadableFolder)]
)]
#[case::each_ignored_or_absent_path(&["echo ignored > apps/web/debug.log"], &["", "web/debug.log", "web/none"], &[("web/debug.log", Refusal::Absent), ("web/none", Refusal::Absent)])]
#[case::folder_beside_the_project(&[], &["../libs"], &[("../libs", Refusal::Absent)])]
#[tokio::test]
async fn paths_no_builder_can_take_are_refused_by_name_and_those_beside_them_are_taken(
    #[case] changes: &[&str],
    #[case] selected: &[&str],
    #[case] refusals: &[(&str, Refusal)],
) -> Result<(), Box<dyn Error>> {
    let (_home, folder) = checkout(changes).await?;
    let working = WorkingTree::read(&folder.join("apps"), None).await?;
    shell(&folder, "chmod -R u+rwX .", &[]).await?;
    let refused = match captured_paths(&working, selected).await {
        Err(SourceError::Refused { paths }) => paths.into_iter().collect::<Vec<_>>(),
        other => return Err(format!("{other:?}").into()),
    };
    assert_eq!(refused, refusals.iter().map(|&(path, reason)| (PathBuf::from(path), reason)).collect::<Vec<_>>());
    assert_eq!(captured_paths(&working, &["api"]).await?.lines().count(), 1, "the file of `api`, beside {refusals:?}");
    Ok(())
}
