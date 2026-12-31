use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any, prop_assert_eq, prop_oneof};
use proptest::{property_test, sample::select};
use rstest::rstest;
use secrecy::ExposeSecret;
use tempfile::{NamedTempFile, TempDir};
use walkdir::WalkDir;
use zirbana_filesystem::Owner;
use zirbana_filesystem::replacement::{Content, Occupied, Placement, Source, place, rename, replace};

use crate::folder_in_memory;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Entry {
    File { bytes: Vec<u8>, mode: u32 },
    Folder(u32),
    Link(PathBuf),
}

pub(super) fn entries(root: &Path) -> io::Result<BTreeMap<PathBuf, Entry>> {
    let read = |entry: Result<walkdir::DirEntry, walkdir::Error>| {
        let entry = entry?;
        let (path, mode) = (entry.path(), fs_err::symlink_metadata(entry.path())?.permissions().mode() & 0o7777);
        let content = match entry.file_type() {
            kind if kind.is_dir() => Entry::Folder(mode),
            kind if kind.is_symlink() => Entry::Link(fs_err::read_link(path)?),
            _ => Entry::File { bytes: fs_err::read(path)?, mode },
        };
        Ok((path.strip_prefix(root).map_err(io::Error::other)?.to_owned(), content))
    };
    WalkDir::new(root).into_iter().map(read).collect()
}

pub(super) fn opened(path: &Path) -> io::Result<(u32, String)> {
    let file = fs_err::File::open(path)?;
    Ok((file.metadata()?.permissions().mode() & 0o7777, io::read_to_string(file)?))
}

fn placement() -> impl Strategy<Value = (&'static str, Content)> {
    let paths = vec!["one", "two", "box", "box/one", "box/two"];
    let file = (select(vec![0o400, 0o666, 0o755]), vec(any::<u8>(), 0..4)).prop_map(|(mode, bytes)| Content::file(bytes, mode));
    let copy = select(paths.clone()).prop_map(|source| Content::Copy(source.into()));
    let content = prop_oneof![3 => file, 3 => copy, 1 => Just(Content::Link("nowhere".into())), 1 => Just(Content::Absent)];
    (prop_oneof![20 => select(paths), 1 => Just("box/..")], content)
}

fn expected_entries(before: &BTreeMap<PathBuf, Entry>, batch: &[(&str, Content)]) -> Option<BTreeMap<PathBuf, Entry>> {
    batch.iter().enumerate().try_fold(before.clone(), |mut entries, (index, (path, content))| {
        let path = Path::new(path);
        let parent = path.file_name().and(path.parent())?;
        let new = match content {
            Content::Absent => Vec::new(),
            Content::Copy(source) => before.iter().filter_map(|(at, entry)| Some((path.join(at.strip_prefix(source).ok()?), entry.clone()))).collect(),
            Content::Link(target) => vec![(path.to_owned(), Entry::Link(target.clone()))],
            Content::File { source: Source::Bytes(bytes), mode, .. } => vec![(path.to_owned(), Entry::File { bytes: bytes.expose_secret().to_vec(), mode: *mode })],
            Content::File { source: Source::File(_), .. } => return None,
        };
        let is_folder = matches!(entries.get(path), Some(Entry::Folder(_))) && !batch.iter().take(index).any(|(outer, _)| path.starts_with(outer));
        let replaces_folder = is_folder && matches!(content, Content::File { .. } | Content::Link(_));
        let is_under_leaf = !new.is_empty() && matches!(entries.get(parent), Some(Entry::File { .. } | Entry::Link(_)));
        (!replaces_folder && !is_under_leaf).then_some(())?;
        entries.retain(|at, _| !at.starts_with(path));
        let folder = entries.get(parent).or_else(|| before.get(Path::new("")))?.clone();
        entries.extend(new.first().map(|_| (parent.to_owned(), folder)).into_iter().chain(new));
        Some(entries)
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn batches_copy_original_entries_and_preserve_paths_on_staging_failure(#[strategy = vec(vec(placement(), 1..5), 1..4)] batches: Vec<Vec<(&'static str, Content)>>) {
    let root = folder_in_memory()?;
    for batch in batches {
        drop(fs_err::create_dir(root.path().join("box")));
        let before = entries(root.path())?;
        let got =
            place(batch.iter().map(|(path, content)| Placement {
                path: root.path().join(path),
                content: if let Content::Copy(source) = content { Content::Copy(root.path().join(source)) } else { content.clone() },
            }));
        let want = expected_entries(&before, &batch);
        prop_assert_eq!((got.is_ok(), entries(root.path())?), (want.is_some(), want.unwrap_or(before)), "{:?} of {:?}", got, batch);
    }
}

#[test]
fn a_batch_reports_and_replaces_only_what_differs() -> io::Result<()> {
    let root = TempDir::new()?;
    let at = |path: &str| root.path().join(path);
    let place_all = |one: Content| place([(at("one"), one), (at("two"), Content::Link("one".into())), (at("box/three"), Content::file("three", 0o644)), (at("never"), Content::Absent)]);
    let inode = |path: &str| fs_err::symlink_metadata(at(path)).map(|metadata| metadata.ino());
    assert_eq!(place_all(Content::file("one", 0o600))?, ["one", "two", "box/three"].map(at).into());
    let before = [inode("one")?, inode("two")?, inode("box/three")?];
    assert_eq!(place_all(Content::file("one", 0o600))?, BTreeSet::new());
    assert_eq!([inode("one")?, inode("two")?, inode("box/three")?], before, "a file that was right already was replaced");
    replace(&at("source"), Some(0o600), b"one".as_slice())?;
    let upload = |mode| Content::File { source: Source::File(at("source")), mode, .. };
    let folder = Content::File { source: Source::File(root.path().to_owned()), mode: 0o600, .. };
    assert_matches!(place([(at("one"), folder)]), Err(refused) if refused.kind() == ErrorKind::InvalidInput, "only a regular file is copied");
    assert_eq!(
        [place_all(upload(0o600))?, place_all(upload(0o640))?, place_all(Content::file("other", 0o640))?, place_all(Content::Link("one".into()))?],
        [vec![], vec!["one"], vec!["one"], vec!["one"]].map(|paths| paths.into_iter().map(at).collect::<BTreeSet<_>>())
    );
    assert_eq!(place([(at("box"), Content::Absent), (at("box/new"), Content::file("new", 0o600))])?, ["box", "box/new"].map(at).into());
    assert_eq!(place([(at("box"), Content::Absent), (at("never"), Content::Copy(at("nothing")))])?, [at("box")].into());
    Ok(())
}

#[test]
fn batches_refuse_writes_through_staged_symlinks_and_keep_moved_files_on_failure() -> io::Result<()> {
    let root = TempDir::new()?;
    let at = |path: &str| root.path().join(path);
    replace(&at("kept/one"), Some(0o600), b"kept".as_slice())?;
    let through = |content| place([Placement { path: at("way"), content: Content::Link("kept".into()) }, Placement { path: at("way/one"), content }]);
    assert_matches!(through(Content::file(b"leak".to_vec(), 0o600)), Err(refused) if refused.kind() == ErrorKind::NotADirectory);
    through(Content::Copy(at("absent")))?;
    assert_eq!((opened(&at("kept/one"))?.1.as_str(), fs_err::read_link(at("way"))?), ("kept", "kept".into()));
    replace(&at("one"), Some(0o600), b"moved".as_slice())?;
    let moved = [("kept", Content::Absent), ("one", Content::Absent), ("way/one", Content::Copy(at("one"))), ("later", Content::file("private", 0o600))];
    assert_matches!(place(moved.map(|(path, content)| Placement { path: at(path), content })), Err(cut) if cut.kind() == ErrorKind::NotFound);
    let left = entries(root.path())?;
    assert!(left.values().any(|entry| *entry == Entry::File { bytes: b"moved".to_vec(), mode: 0o600 }), "{left:?}");
    assert!(!left.values().any(|entry| *entry == Entry::File { bytes: b"private".to_vec(), mode: 0o600 }), "a file that was only staged stays: {left:?}");
    Ok(())
}

#[test]
fn a_folder_takes_a_free_name_and_another_only_in_exchange() -> io::Result<()> {
    let root = TempDir::new()?;
    let [new, old, free] = ["new", "old", "deep/free"].map(|name| root.path().join(name));
    place([(new.join("text"), Content::file("new", 0o600)), (old.join("text"), Content::file("old", 0o600))])?;
    let texts = || Ok::<_, io::Error>([opened(&new.join("text"))?.1, opened(&old.join("text"))?.1]);
    assert_matches!(rename(&new, &old, Occupied::Refuse), Err(taken) if taken.kind() == ErrorKind::AlreadyExists);
    assert_eq!(texts()?, ["new", "old"], "after a refusal");
    rename(&new, &old, Occupied::Exchange)?;
    assert_eq!(texts()?, ["old", "new"], "after an exchange");
    rename(&old, &free, Occupied::Refuse)?;
    assert_eq!((fs_err::exists(&old)?, opened(&free.join("text"))?.1.as_str()), (false, "new"));
    Ok(())
}

#[test]
fn readers_observe_complete_versions_with_their_modes() -> io::Result<()> {
    let folder = folder_in_memory()?;
    let path = folder.path().join("state");
    let version = |turn: u8| (if turn.is_multiple_of(2) { 0o600 } else { 0o666 }, char::from(turn).to_string().repeat(1 + 64 * usize::from(turn)));
    let placing = |turn: u8| {
        let (mode, text) = version(turn);
        let cut = text.as_bytes().take(1).chain(fs_err::File::open(folder.path())?);
        assert_matches!(replace(&path, Some(mode), cut), Err(refused) if refused.kind() == ErrorKind::IsADirectory);
        replace(&path, Some(mode), text.as_bytes())?;
        place([Placement { path: path.clone(), content: Content::file(text.into_bytes(), mode) }]).map(drop)
    };
    placing(0)?;
    let reading = || {
        let got = opened(&path)?;
        let turn = got.1.chars().next().and_then(|first| u8::try_from(first).ok()).unwrap_or_default();
        assert_eq!(got, version(turn), "a part of version {turn}");
        Ok(())
    };
    crate::observe(|| (1..=200).try_for_each(placing), reading)
}

#[test]
fn a_replacement_without_a_mode_keeps_the_one_the_file_has() -> io::Result<()> {
    let folder = TempDir::new()?;
    let [path, usual] = ["state", "usual"].map(|name| folder.path().join(name));
    drop(fs_err::File::create(&usual)?);
    replace(&path, None, b"first".as_slice())?;
    assert_eq!(opened(&path)?, (opened(&usual)?.0, "first".to_owned()), "a new file has the mode any program of this user gives it");
    replace(&path, Some(0o640), b"second".as_slice())?;
    replace(&path, None, b"third".as_slice())?;
    assert_eq!(opened(&path)?, (0o640, "third".to_owned()));
    Ok(())
}

#[rstest]
fn text_that_names_no_account_is_refused(#[values("", ":tls", "mosquitto:", "mosquitto:tls:tls", "etc/mosquitto", "mosquitto tls", "4294967295", "4294967296", "0:4294967296")] text: &str) {
    assert_matches!(text.parse::<Owner>(), Err(refused) if refused.kind() == ErrorKind::InvalidInput, "`{text}`");
}

#[rstest]
fn a_file_keeps_its_owner_when_nobody_has_the_next_one(#[values("a-user-nobody-has", "0:a-group-nobody-has")] unknown: &str) -> io::Result<()> {
    let file = NamedTempFile::new()?;
    let owner = || file.as_file().metadata().map(|metadata| (metadata.uid(), metadata.gid()));
    let (user, group) = owner()?;
    format!("{user}:{group}").parse::<Owner>()?.give(file.path())?;
    assert_matches!(unknown.parse::<Owner>()?.give(file.path()), Err(refused) if refused.kind() == ErrorKind::InvalidInput, "`{unknown}`");
    assert_eq!(owner()?, (user, group));
    Ok(())
}
