use core::assert_matches;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::thread;

use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::select;
use tempfile::TempDir;
use walkdir::WalkDir;
use zirbana_filesystem::replacement::{Content, Placement, place, replace};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Entry {
    Leaf(Content),
    Folder(u32),
}

pub(super) fn entries(root: &Path) -> io::Result<BTreeMap<PathBuf, Entry>> {
    let read = |entry: Result<walkdir::DirEntry, walkdir::Error>| {
        let entry = entry?;
        let (path, mode) = (entry.path(), fs_err::symlink_metadata(entry.path())?.permissions().mode() & 0o7777);
        let held = match entry.file_type() {
            kind if kind.is_dir() => Entry::Folder(mode),
            kind if kind.is_symlink() => Entry::Leaf(Content::Link(fs_err::read_link(path)?)),
            _ => Entry::Leaf(Content::File { bytes: fs_err::read(path)?, mode }),
        };
        Ok((path.strip_prefix(root).map_err(io::Error::other)?.to_owned(), held))
    };
    WalkDir::new(root).into_iter().map(read).collect()
}

pub(super) fn opened(path: &Path) -> io::Result<(u32, String)> {
    let file = fs_err::File::open(path)?;
    Ok((file.metadata()?.permissions().mode() & 0o7777, io::read_to_string(file)?))
}

pub(super) fn watched<T: Send>(work: impl FnOnce() -> T + Send, read: impl Fn() -> io::Result<()>) -> io::Result<T> {
    thread::scope(|scope| {
        let working = scope.spawn(work);
        while !working.is_finished() {
            read()?;
        }
        working.join().map_err(|_| io::Error::other("the watched work panicked"))
    })
}

fn placement() -> impl Strategy<Value = (&'static str, Content)> {
    let paths = vec!["one", "two", "box", "box/one", "box/two"];
    let file = (select(vec![0o400, 0o666, 0o755]), vec(any::<u8>(), 0..4)).prop_map(|(mode, bytes)| Content::File { bytes, mode });
    let copy = select(paths.clone()).prop_map(|source| Content::Copy(source.into()));
    let content = prop_oneof![3 => file, 3 => copy, 1 => Just(Content::Link("nowhere".into())), 1 => Just(Content::Absent)];
    (prop_oneof![20 => select(paths), 1 => Just("box/..")], content)
}

fn placed(before: &BTreeMap<PathBuf, Entry>, batch: &[(&str, Content)]) -> Option<BTreeMap<PathBuf, Entry>> {
    batch.iter().enumerate().try_fold(before.clone(), |mut held, (index, (stated, content))| {
        let path = Path::new(stated);
        let parent = path.file_name().and(path.parent())?;
        let new = match content {
            Content::Absent => Vec::new(),
            Content::Copy(source) => before.iter().filter_map(|(at, entry)| Some((path.join(at.strip_prefix(source).ok()?), entry.clone()))).collect(),
            leaf => vec![(path.to_owned(), Entry::Leaf(leaf.clone()))],
        };
        let is_folder = matches!(held.get(path), Some(Entry::Folder(_))) && !batch.iter().take(index).any(|(outer, _)| path.starts_with(outer));
        let loses_folder = is_folder && matches!(content, Content::File { .. } | Content::Link(_));
        let is_under_leaf = !new.is_empty() && matches!(held.get(parent), Some(Entry::Leaf(_)));
        held.retain(|at, _| !at.starts_with(path));
        let folder = held.get(parent).or(before.get(Path::new("")))?.clone();
        held.extend(new.first().map(|_| (parent.to_owned(), folder)));
        held.extend(new);
        (!loses_folder && !is_under_leaf).then_some(held)
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_batch_reads_what_was_there_and_is_placed_whole_or_not_at_all(#[strategy = vec(vec(placement(), 1..5), 1..4)] batches: Vec<Vec<(&'static str, Content)>>) {
    let root = TempDir::new()?;
    for batch in batches {
        drop(fs_err::create_dir(root.path().join("box")));
        let before = entries(root.path())?;
        let got = place(batch.iter().map(|(path, stated)| {
            let content = if let Content::Copy(source) = stated { Content::Copy(root.path().join(source)) } else { stated.clone() };
            Placement { path: root.path().join(path), content }
        }));
        let want = placed(&before, &batch);
        prop_assert_eq!((got.is_ok(), entries(root.path())?), (want.is_some(), want.unwrap_or(before)), "{:?} of {:?}", got, batch);
    }
}

#[test]
fn a_batch_reaches_nothing_through_a_link_it_places_and_loses_nothing_it_moves() -> io::Result<()> {
    let root = TempDir::new()?;
    let at = |path: &str| root.path().join(path);
    replace(&at("kept/one"), 0o600, b"kept".as_slice())?;
    let through = |content| place([Placement { path: at("way"), content: Content::Link("kept".into()) }, Placement { path: at("way/one"), content }]);
    assert_matches!(through(Content::File { bytes: b"leak".to_vec(), mode: 0o600 }), Err(refused) if refused.kind() == ErrorKind::NotADirectory);
    through(Content::Copy(at("absent")))?;
    assert_eq!((opened(&at("kept/one"))?.1.as_str(), fs_err::read_link(at("way"))?), ("kept", "kept".into()));
    replace(&at("one"), 0o600, b"moved".as_slice())?;
    let moved = [("kept", Content::Absent), ("one", Content::Absent), ("way/one", Content::Copy(at("one")))];
    assert_matches!(place(moved.map(|(path, content)| Placement { path: at(path), content })), Err(cut) if cut.kind() == ErrorKind::NotFound);
    let left = entries(root.path())?;
    assert!(left.values().any(|entry| *entry == Entry::Leaf(Content::File { bytes: b"moved".to_vec(), mode: 0o600 })), "{left:?}");
    Ok(())
}

#[test]
fn a_reader_finds_each_version_whole_with_its_mode_and_a_cut_one_never() -> io::Result<()> {
    let folder = TempDir::new()?;
    let path = folder.path().join("state");
    let version = |turn: u8| (if turn.is_multiple_of(2) { 0o600 } else { 0o666 }, char::from(turn).to_string().repeat(1 + 64 * usize::from(turn)));
    let placing = |turn: u8| {
        let (mode, text) = version(turn);
        let cut = text.as_bytes().take(1).chain(fs_err::File::open(folder.path())?);
        assert_matches!(replace(&path, mode, cut), Err(refused) if refused.kind() == ErrorKind::IsADirectory);
        replace(&path, mode, text.as_bytes())?;
        place([Placement { path: path.clone(), content: Content::File { bytes: text.into_bytes(), mode } }])
    };
    placing(0)?;
    let reading = || {
        let got = opened(&path)?;
        let turn = got.1.chars().next().and_then(|first| u8::try_from(first).ok()).unwrap_or_default();
        assert_eq!(got, version(turn), "a part of version {turn}");
        Ok(())
    };
    watched(|| (1..=200).try_for_each(placing), reading)?
}
