use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use proptest::arbitrary::any;
use proptest::collection::{btree_map, vec};
use proptest::sample::select;
use proptest::strategy::{Just, Strategy};
use proptest::test_runner::Config;
use proptest::{option, prop_assert_eq, prop_oneof, property_test};
use tempfile::TempDir;
use zirbana_filesystem::{replace, replacement};

use crate::fixtures::{Tree, watched};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Source<'case> {
    file: &'case Path,
    before: &'case Tree,
    rest: &'case [u8],
    is_cut: bool,
}

impl Read for Source<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        assert_eq!(Tree::at(self.file)?, *self.before, "what stands there while its replacement arrives");
        if self.is_cut && self.rest.is_empty() { Err(ErrorKind::ConnectionReset.into()) } else { self.rest.read(buffer) }
    }
}

fn file() -> impl Strategy<Value = (u32, Vec<u8>)> { (select(vec![0o400, 0o600, 0o644, 0o666, 0o755]), vec(any::<u8>(), 0..24)) }

fn tree() -> impl Strategy<Value = Tree> {
    let leaf = prop_oneof![file().prop_map(|(mode, bytes)| Tree::File(mode, bytes)), select(vec!["a", "../nowhere", "/etc"]).prop_map(|target| Tree::Link(target.into()))];
    let held = leaf.prop_recursive(2, 8, 3, |inner| {
        let entries = btree_map("[a-c]".prop_map(Into::into), inner, 0..3);
        (select(vec![0o700, 0o755, 0o777]), entries).prop_map(|(mode, entries)| Tree::Folder(mode, entries))
    });
    prop_oneof![1 => Just(Tree::Absent), 5 => held]
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_file_is_replaced_whole_with_its_mode_or_stays_as_it_was(
    #[strategy = option::of(file())] earlier: Option<(u32, Vec<u8>)>,
    #[strategy = file()] later: (u32, Vec<u8>),
    is_cut: bool,
    is_callers: bool,
) {
    let folder = TempDir::new()?;
    let keys = folder.path().join("keys");
    let file = keys.join("app.key");
    let before = earlier.map_or(Tree::Absent, |(mode, bytes)| Tree::File(mode, bytes));
    before.plant(&file)?;
    let (mode, bytes) = later;
    let source = Source { file: &file, before: &before, rest: &bytes, is_cut };
    let placed = if is_callers { replacement::create(&file, mode, source) } else { replace(&file, mode, source) };
    let want = if is_cut { before } else { Tree::File(mode, bytes) };
    let entries = usize::from(want != Tree::Absent);
    prop_assert_eq!((placed.is_ok(), Tree::at(&file)?, fs_err::read_dir(keys)?.count()), (!is_cut, want, entries), "{:?}", placed);
}

#[test]
fn a_reader_in_a_loop_finds_each_version_whole_with_its_mode_and_the_link_beside_it() -> io::Result<()> {
    let folder = TempDir::new()?;
    let [file, name] = ["state", "current"].map(|name| folder.path().join(name));
    let version = |turn: u8| (if turn.is_multiple_of(2) { 0o600 } else { 0o666 }, vec![turn; 1 + 64 * usize::from(turn)]);
    let place = |turn: u8| {
        let (mode, bytes) = version(turn);
        replace(&file, mode, bytes.as_slice())?;
        replacement::link(Path::new(&turn.to_string()), &name)
    };
    place(0)?;
    watched(
        || (1..=200).try_for_each(place),
        || {
            let mut opened = fs_err::File::open(&file)?;
            let mode = opened.metadata()?.permissions().mode() & 0o777;
            let mut bytes = Vec::new();
            opened.read_to_end(&mut bytes)?;
            let turn = bytes.first().copied().unwrap_or_default();
            assert_eq!((mode, bytes), version(turn), "a reader finds a part of version {turn}");
            fs_err::read_link(&name).map(drop)
        },
    )?
}

#[property_test(config = Config::with_cases(96))]
fn a_copy_is_its_source_whatever_stood_there_and_outlives_it(#[strategy = tree()] source: Tree, #[strategy = tree()] former: Tree) {
    let folder = TempDir::new()?;
    let [live, kept] = ["live", "undo/kept"].map(|path| folder.path().join(path));
    let held = || Ok::<_, io::Error>([Tree::at(&live)?, Tree::at(&kept)?]);
    source.plant(&live)?;
    former.plant(&kept)?;
    replacement::copy(&live, &kept)?;
    prop_assert_eq!(held()?, [source.clone(), source.clone()]);
    replacement::remove(&live)?;
    prop_assert_eq!(held()?, [Tree::Absent, source.clone()]);
    replacement::copy(&kept, &live)?;
    replacement::remove(&kept)?;
    replacement::remove(&kept)?;
    prop_assert_eq!(held()?, [source, Tree::Absent]);
}
