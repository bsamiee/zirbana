use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::errors::{Pointer, Refusal, Segment, Site, Subject, grouped};
use crate::project::Document;
use crate::reference::{Address, LOCAL};
use crate::{decoding::read, environment::Environment};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
#[display(
    "{}{refusal}{}",
    position.iter().format_with("", |place, write| write(&format_args!("{place}: "))),
    related.iter().format_with("", |place, write| write(&format_args!("\n  related: {place}")))
)]
pub struct Diagnostic {
    pub position: Option<SourcePosition>,
    pub related: Vec<SourcePosition>,
    pub refusal: Refusal,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{}:{_1}", _0.display())]
pub struct SourcePosition(pub PathBuf, pub NonZero<u32>);

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceMap(#[serde_as(as = "Vec<(_, _)>")] BTreeMap<Pointer, BTreeSet<SourcePosition>>);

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
        let others = document.environments.iter().rev().filter(|_| environment.is_none()).flat_map(|environment| environment.declarations().into_iter().rev());
        let declared = others.chain(document.declarations(environment).into_iter().rev()).map(|declaration| (declaration.address, declaration.at)).collect::<BTreeMap<_, _>>();
        let within = environment.map(|environment| Address::from(&environment.id));
        let position = |site: &Site| self.position(&pointer(&declared, within.as_ref(), site));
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
    match subject {
        Subject::Backend => field.clone(),
        Subject::Local => Pointer(vec![Segment::Key(LOCAL.to_owned())]).join(field.0.iter().cloned()),
        Subject::Declared(address) if let Some(held) = declared.get(address) => pointer(declared, within, held).join(field.0.iter().cloned()),
        Subject::Declared(address) => {
            let mut owners = iter::successors(address.parent(), Address::parent).chain(within.cloned());
            owners.find_map(|owner| declared.get(&owner)).map_or_else(Pointer::default, |held| pointer(declared, within, held))
        }
    }
}
