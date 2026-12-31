use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};

use crate::environment::Environment;
use crate::errors::{Pointer, Refusal, Segment, Site, Subject};
use crate::project::Document;
use crate::reference::{Address, LOCAL};
use crate::values::View;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display(
    "{}{message}{}",
    position.iter().format_with("", |place, write| write(&format_args!("{place}: "))),
    related.iter().format_with("", |place, write| write(&format_args!("\n  related: {place}")))
)]
#[schemars(rename = "Diagnostic")]
pub struct Diagnostic<Message = Refusal> {
    pub message: Message,
    pub position: Option<Position>,
    pub related: Vec<Position>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("{}:{line}", file.display())]
pub struct Position {
    pub file: PathBuf,
    pub line: NonZero<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(from = "Vec<(Pointer, PathBuf, NonZero<u32>)>")]
pub struct SourceMap(BTreeMap<Pointer, Position>);

impl From<Vec<(Pointer, PathBuf, NonZero<u32>)>> for SourceMap {
    fn from(rows: Vec<(Pointer, PathBuf, NonZero<u32>)>) -> Self { Self(rows.into_iter().map(|(path, file, line)| (path, Position { file, line })).collect()) }
}

impl Serialize for SourceMap {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_seq(self.0.iter().map(|(path, Position { file, line })| (path, file, line))) }
}

impl SourceMap {
    pub fn position(&self, pointer: &Pointer) -> Option<&Position> {
        iter::successors(Some(pointer.0.as_slice()), |steps| steps.split_last().map(|(_, parent)| parent)).find_map(|prefix| self.0.get(prefix))
    }

    pub fn shape(&self, error: &serde_path_to_error::Error<serde_json::Error>) -> Option<&Position> {
        let path = error.path().iter().map_while(|segment| match segment {
            serde_path_to_error::Segment::Seq { index } => Some(Segment::Index(*index)),
            serde_path_to_error::Segment::Map { key } | serde_path_to_error::Segment::Enum { variant: key } => Some(Segment::Key(key.clone())),
            serde_path_to_error::Segment::Unknown => None,
        });
        self.position(&Pointer(path.collect()))
    }

    pub fn locate(&self, document: &Document, environment: Option<&Environment>, refusals: NEVec<Refusal>) -> NEVec<Diagnostic> {
        let views = environment.map_or_else(|| document.views().collect(), |environment| vec![View { document, environment: Some(environment) }]);
        let declarations = views.into_iter().rev().flat_map(|view| view.declarations().into_iter().rev());
        let declared = declarations.map(|declaration| (declaration.address, declaration.at)).collect::<BTreeMap<_, _>>();
        let within = environment.map(|environment| Address::from(&environment.id));
        let position = |site: &Site| self.position(&pointer(&declared, within.as_ref(), site));
        refusals
            .into_nonempty_iter()
            .map(|refusal| {
                let at = position(&refusal.at);
                let related = refusal.related.iter().filter_map(position).filter(|&found| Some(found) != at).collect::<BTreeSet<_>>();
                Diagnostic { message: refusal, position: at.cloned(), related: related.into_iter().cloned().collect() }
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
