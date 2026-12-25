use core::assert_matches;
use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::panic::resume_unwind;
use std::path::Path;
use std::thread;

use proptest::arbitrary::any;
use proptest::collection::{btree_map, vec};
use proptest::sample::select;
use proptest::strategy::{Just, Strategy};
use proptest::test_runner::Config;
use proptest::{prop_assert_eq, prop_oneof, property_test};
use tempfile::TempDir;
use zirbana_filesystem::replacement::{self, Content, Placement, Taken, place, publish, replace};

// --- [FIXTURES] ------------------------------------------------------------------------

const PATHS: [&str; 5] = ["one", "two", "box", "box/one", "box/two"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Tree {
    Leaf(Content),
    Folder(u32, BTreeMap<String, Self>),
}

pub(super) fn plant(folder: &Path, held: &BTreeMap<String, Tree>) -> io::Result<()> {
    held.iter().try_for_each(|(name, tree)| match (folder.join(name), tree) {
        (path, Tree::Leaf(content)) => place([Placement { path, content: content.clone() }]),
        (path, Tree::Folder(mode, nested)) => {
            fs_err::create_dir(&path)?;
            plant(&path, nested)?;
            fs_err::set_permissions(path, Permissions::from_mode(*mode))
        }
    })
}

pub(super) fn entries(folder: &Path) -> io::Result<BTreeMap<String, Tree>> {
    let read = |entry: fs_err::DirEntry| {
        let (path, held) = (entry.path(), entry.metadata()?);
        let mode = held.permissions().mode() & 0o7777;
        let tree = match held.file_type() {
            kind if kind.is_dir() => Tree::Folder(mode, entries(&path)?),
            kind if kind.is_symlink() => Tree::Leaf(Content::Link(fs_err::read_link(path)?)),
            _ => Tree::Leaf(Content::File { bytes: fs_err::read(path)?, mode }),
        };
        Ok((entry.file_name().display().to_string(), tree))
    };
    fs_err::read_dir(folder)?.map(|entry| entry.and_then(read)).collect()
}

pub(super) fn watched<T: Send>(work: impl FnOnce() -> T + Send, read: impl Fn() -> io::Result<()>) -> io::Result<T> {
    thread::scope(|scope| {
        let working = scope.spawn(work);
        while !working.is_finished() {
            read()?;
        }
        Ok(working.join().unwrap_or_else(|panic| resume_unwind(panic)))
    })
}

fn leaf() -> impl Strategy<Value = Content> {
    let file = (select(vec![0o400, 0o600, 0o666, 0o755]), vec(any::<u8>(), 0..4)).prop_map(|(mode, bytes)| Content::File { bytes, mode });
    prop_oneof![4 => file, 1 => Just(Content::Link("nowhere".into()))]
}

fn folder(entry: impl Strategy<Value = Tree>) -> impl Strategy<Value = (u32, BTreeMap<String, Tree>)> {
    (select(vec![0o700, 0o777]), btree_map(select(vec!["one", "two"]).prop_map(str::to_owned), entry, 0..3))
}

fn found(held: &BTreeMap<String, Tree>, path: &str) -> Option<Tree> {
    match path.split_once('/').map(|(outer, inner)| (held.get(outer), inner)) {
        None => held.get(path).cloned(),
        Some((Some(Tree::Folder(_, nested)), inner)) => nested.get(inner).cloned(),
        Some(_) => None,
    }
}

fn placed(before: &BTreeMap<String, Tree>, made: u32, batch: &[(&str, Content)]) -> Option<BTreeMap<String, Tree>> {
    batch.iter().try_fold(before.clone(), |mut held, (path, content)| {
        let (stated, is_leaf) = match content {
            Content::Absent => (None, false),
            Content::Copy(source) => (found(before, source.to_str()?), false),
            leaf => (Some(Tree::Leaf(leaf.clone())), true),
        };
        let (outer, inner) = path.split_once('/').map_or((*path, None), |(outer, inner)| (outer, Some(inner)));
        let next = match (inner, held.remove(outer), stated) {
            (Some(".."), ..) => return None,
            (None, Some(Tree::Folder(..)), _) if is_leaf => return None,
            (None, _, stated) => stated,
            (Some(inner), Some(Tree::Folder(mode, mut nested)), stated) => {
                nested.remove(inner);
                nested.extend(stated.map(|tree| (inner.to_owned(), tree)));
                Some(Tree::Folder(mode, nested))
            }
            (Some(_), kept, None) => kept,
            (Some(inner), None, Some(tree)) => Some(Tree::Folder(made, BTreeMap::from([(inner.to_owned(), tree)]))),
            (Some(_), Some(Tree::Leaf(_)), Some(_)) => return None,
        };
        held.extend(next.map(|tree| (outer.to_owned(), tree)));
        Some(held)
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = Config::with_cases(512))]
fn a_batch_reads_what_was_there_and_is_placed_in_order_or_not_at_all(
    #[strategy = folder(leaf().prop_map(Tree::Leaf))] nested: (u32, BTreeMap<String, Tree>),
    #[strategy = folder(prop_oneof![leaf().prop_map(Tree::Leaf), folder(leaf().prop_map(Tree::Leaf)).prop_map(|(mode, held)| Tree::Folder(mode, held))])] beside: (u32, BTreeMap<String, Tree>),
    #[strategy = Just([PATHS.as_slice(), &["box/.."]].concat()).prop_shuffle()] paths: Vec<&'static str>,
    #[strategy = vec(prop_oneof![Just(Content::Absent), leaf(), select(PATHS.to_vec()).prop_map(|path| Content::Copy(path.into()))], 1..5)] contents: Vec<Content>,
) {
    let home = TempDir::new()?;
    let root = home.path().join("root");
    fs_err::create_dir(&root)?;
    let made = fs_err::metadata(&root)?.permissions().mode() & 0o7777;
    let before = beside.1.into_iter().chain([("box".to_owned(), Tree::Folder(nested.0, nested.1))]).collect::<BTreeMap<_, _>>();
    plant(&root, &before)?;
    let batch = paths.into_iter().zip(contents).collect::<Vec<_>>();
    let got = place(batch.iter().map(|(path, content)| Placement {
        path: root.join(path),
        content: match content {
            Content::Copy(source) => Content::Copy(root.join(source)),
            stated => stated.clone(),
        },
    }));
    let want = placed(&before, made, &batch);
    prop_assert_eq!((got.is_ok(), entries(&root)?), (want.is_some(), want.unwrap_or(before)), "{:?}", got);
}

#[test]
fn a_reader_finds_every_version_whole_with_its_mode_by_each_way_to_place_it() -> io::Result<()> {
    let folder = TempDir::new()?;
    let at = |name: &str| folder.path().join(name);
    let version = |turn: u8| (if turn.is_multiple_of(2) { 0o600 } else { 0o666 }, vec![turn; 1 + 64 * usize::from(turn)]);
    let publishing = |turn: u8, taken| {
        let ((mode, bytes), staged) = (version(turn), TempDir::new_in(folder.path())?);
        replace(&staged.path().join("file"), mode, bytes.as_slice())?;
        publish(staged, &at("published"), taken)
    };
    let placing = |turn: u8| {
        let (mode, bytes) = version(turn);
        replace(&at("replaced"), mode, bytes.as_slice())?;
        let cut = bytes.as_slice().take(1).chain(fs_err::File::open(folder.path())?);
        assert_matches!(replace(&at("replaced"), mode, cut), Err(refused) if refused.kind() == ErrorKind::IsADirectory);
        replacement::create(&at("created"), mode, bytes.as_slice())?;
        place([Placement { path: at("placed"), content: Content::File { bytes, mode } }])?;
        publishing(turn, Taken::Exchange)
    };
    let read = || {
        ["replaced", "created", "placed", "published/file"].iter().try_for_each(|name| {
            let (mut file, mut bytes) = (fs_err::File::open(at(name))?, Vec::new());
            let mode = file.metadata()?.permissions().mode() & 0o7777;
            file.read_to_end(&mut bytes)?;
            let turn = bytes.first().copied().unwrap_or_default();
            assert_eq!((mode, bytes), version(turn), "a part of version {turn} is {name}");
            Ok(())
        })
    };
    placing(0)?;
    watched(|| (1..=200).try_for_each(placing), read)??;
    publishing(1, Taken::Keep)?;
    assert_eq!((fs_err::read(at("published/file"))?, entries(folder.path())?.len()), (version(200).1, 4), "a kept folder stays, and nothing staged does");
    Ok(())
}
