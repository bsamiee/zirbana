use core::{assert_matches, fmt::Display};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use zirbana_state::{Blob, Claim, Document, Partition, Readers, Scope, StateFailure, Store};
use zirbana_state_tests::{Memory, holder};

// --- [VALUES] --------------------------------------------------------------------------

const PLAINTEXT: &str = "correct horse";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Part {
    Partition(&'static str),
    Document(&'static str),
}

impl Part {
    const ALL: [Self; 7] =
        [Self::Partition(""), Self::Partition("runs"), Self::Partition("runs/1"), Self::Document("views/theme"), Self::Document("views/size"), Self::Document("runs/notice"), Self::Document("first")];

    pub(crate) async fn read(self, root: &Partition) -> Result<Option<String>, StateFailure> {
        match self {
            Self::Partition(path) => {
                let place = descendant(root, path);
                let state = place.inspect::<String, Record>().await?.state;
                let Some((_, Record { text, input })) = state.iter().next() else { return Ok(None) };
                assert_eq!(place.open(input).await?, text.as_bytes(), "the blob of {place}");
                Ok(Some(text.clone()))
            }
            Self::Document(path) => document(root, path).read().await,
        }
    }

    pub(crate) async fn write(self, root: &Partition, value: Option<u8>) -> Result<(), StateFailure> {
        match (self, value) {
            (Self::Partition(path), Some(value)) => claim(&descendant(root, path)).await?.during(async |claim| record(claim, value).await).await,
            (Self::Partition(path), None) => {
                let (place, former) = (descendant(root, path), descendant(root, path).location().await?);
                claim(&place).await?.reset().await?;
                assert_ne!(place.location().await?, former, "a plan from before the reset of {place} would fit");
                Ok(())
            }
            (Self::Document(path), Some(value)) => document(root, path).write(&text(value)).await,
            (Self::Document(path), None) => document(root, path).remove().await,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    text: String,
    input: Blob,
}

#[derive(Debug, Default)]
pub(crate) struct Tree {
    values: BTreeMap<Part, u8>,
    inputs: BTreeMap<&'static str, Blob>,
}

impl Tree {
    pub(crate) async fn planted(root: &Partition) -> Result<Self, StateFailure> {
        let (mut tree, [planted @ .., _begins_later]) = (Self::default(), Part::ALL);
        tree.edit(root, &planted.map(|part| (part, Some(1)))).await?;
        tree.attach(root, "ended").await.map(|()| tree)
    }

    pub(crate) fn objects(&self) -> usize { self.values.keys().map(|part| if matches!(part, Part::Partition(_)) { 3 } else { 1 }).sum::<usize>() + 2 * self.inputs.len() }
    pub(crate) fn places(&self) -> usize { self.values.len() + self.inputs.len() }

    // --- [CHANGES]

    pub(crate) fn set(&mut self, part: Part, value: Option<u8>) {
        self.values.remove(&part);
        self.values.extend(value.map(|value| (part, value)));
    }

    pub(crate) async fn edit(&mut self, root: &Partition, edits: &[(Part, Option<u8>)]) -> Result<(), StateFailure> {
        for &(part, value) in edits {
            match part.write(root, value).await {
                Err(StateFailure::Moved { .. }) => (),
                written => written.map(|()| self.set(part, value))?,
            }
        }
        Ok(())
    }

    pub(crate) async fn renew(&mut self, root: &Partition) -> Result<(), StateFailure> { self.edit(root, &Part::ALL.map(|part| (part, Some(9)))).await }

    pub(crate) async fn attach(&mut self, root: &Partition, path: &'static str) -> Result<(), StateFailure> {
        let attaching = claim(&descendant(root, path)).await?.during(async |claim| claim.attach(&String::new(), PLAINTEXT.into()).await);
        self.inputs.insert(path, attaching.await?);
        Ok(())
    }

    // --- [EXPECTATIONS]

    pub(crate) async fn assert_at(&self, root: &Partition, context: impl Display) -> Result<(), StateFailure> {
        for part in Part::ALL {
            assert_eq!(part.read(root).await?, self.values.get(&part).copied().map(text), "{part:?} of {root}, {context}");
        }
        for (path, input) in &self.inputs {
            assert_eq!(descendant(root, path).open(input).await?, PLAINTEXT.as_bytes(), "the blob beside no record in {path} of {root}, {context}");
        }
        Ok(())
    }

    pub(crate) async fn assert_closed(&self, root: &Partition, context: impl Display) {
        for part in self.values.keys() {
            assert_matches!(part.read(root).await, Err(StateFailure::Key(_)), "{part:?} of {root}, {context}");
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn text(value: u8) -> String { format!("{PLAINTEXT} {value}") }
pub(crate) async fn claim(place: &Partition) -> Result<Claim<String, Record>, StateFailure> { place.claim(Scope::everything(), &holder("ann")).await }

pub(crate) async fn record(claim: &Claim<String, Record>, value: u8) -> Result<(), StateFailure> {
    let (address, text) = ("web".to_owned(), text(value));
    let input = claim.attach(&address, text.clone().into_bytes()).await?;
    claim.set(address.clone(), Some(Record { text, input: input.clone() })).await?;
    claim.retain_attached(&address, &BTreeSet::from([input])).await
}

pub(crate) async fn transfer(from: &Partition, to: &Partition) -> Result<(), StateFailure> { from.transfer(to, &holder("ann"), &[]).await }
pub(crate) async fn share(root: &Partition, readers: &Readers) -> Result<(), StateFailure> { root.share(readers, &holder("ann"), &[]).await }

pub(crate) async fn plaintext_objects(memory: &Memory) -> Result<Vec<Path>, StateFailure> {
    let read = async |path: Path| {
        let stored = memory.read(&path).await?;
        let found = stored.is_some_and(|entry| entry.bytes.windows(PLAINTEXT.len()).any(|window| window == PLAINTEXT.as_bytes()));
        Ok::<_, StateFailure>(found.then_some(path))
    };
    join_all(memory.list(&Path::default()).await?.into_iter().map(read)).await.into_iter().filter_map(Result::transpose).collect()
}

fn descendant(root: &Partition, path: &str) -> Partition { path.split_terminator('/').fold(root.clone(), |place, name| place.child(name)) }

fn document(root: &Partition, path: &str) -> Document<String> {
    let (within, name) = path.rsplit_once('/').unwrap_or(("", path));
    descendant(root, within).document(name)
}
