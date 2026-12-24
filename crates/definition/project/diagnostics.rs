use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};

use crate::decoding::read;
use crate::environment::Environment;
use crate::errors::{Pointer, Refusal, Segment, Site, Subject, grouped};
use crate::project::Document;
use crate::reference::{Address, LOCAL};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Diagnostic {
    pub position: Option<SourcePosition>,
    pub related: Vec<SourcePosition>,
    pub refusal: Refusal,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourcePosition(pub PathBuf, pub NonZero<u32>);

#[derive(Debug)]
pub struct SourceMap(BTreeMap<Pointer, BTreeSet<SourcePosition>>);

impl SourceMap {
    pub fn read(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> {
        read::<Vec<(Pointer, PathBuf, NonZero<u32>)>>(bytes).map(|rows| Self(grouped(rows.into_iter().map(|(path, file, line)| (path, [SourcePosition(file, line)])))))
    }

    #[must_use]
    pub fn position(&self, pointer: &Pointer) -> Option<&SourcePosition> {
        let steps = pointer.0.as_slice();
        iter::successors(Some(steps), |steps| steps.split_last().map(|(_, parent)| parent)).find_map(|prefix| self.0.get(prefix).filter(|sites| sites.len() == 1).and_then(BTreeSet::first))
    }

    #[must_use]
    pub fn shape(&self, error: &serde_path_to_error::Error<serde_json::Error>) -> Option<&SourcePosition> {
        let path = error.path().iter().map_while(|segment| match segment {
            serde_path_to_error::Segment::Seq { index } => Some(Segment::Index(*index)),
            serde_path_to_error::Segment::Map { key } | serde_path_to_error::Segment::Enum { variant: key } => Some(Segment::Key(key.clone())),
            serde_path_to_error::Segment::Unknown => None,
        });
        self.position(&Pointer(path.collect()))
    }

    #[must_use]
    pub fn locate(&self, document: &Document, environment: Option<&Environment>, refusals: NEVec<Refusal>) -> NEVec<Diagnostic> {
        let scopes = iter::chain([environment], document.environments.iter().filter(|_| environment.is_none()).map(Some));
        let declared = scopes.flat_map(|scope| document.declarations(scope)).map(|declaration| (declaration.address, declaration.at)).rev().collect::<BTreeMap<_, _>>();
        let position = |site: &Site| self.position(&pointer(&declared, environment.map(|scope| Address::from(&scope.id)).as_ref(), site));
        refusals
            .into_nonempty_iter()
            .map(|refusal| {
                let at = position(&refusal.at);
                let related = refusal.related.iter().filter_map(position).filter(|&found| Some(found) != at).collect::<BTreeSet<_>>();
                Diagnostic { position: at.cloned(), related: related.into_iter().cloned().collect(), refusal }
            })
            .collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn pointer(declared: &BTreeMap<Address, Site>, within: Option<&Address>, Site { subject, field }: &Site) -> Pointer {
    let above = match subject {
        Subject::Backend => Pointer::default(),
        Subject::Local => Pointer(vec![Segment::Key(LOCAL.to_owned())]),
        Subject::Declared(address) => declared.get(address).or_else(|| declared.get(within?)).map_or_else(Pointer::default, |held| pointer(declared, within, held)),
    };
    above.join(field.0.iter().cloned())
}
