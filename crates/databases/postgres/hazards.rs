use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HAZARDS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "SchemaRisk"))]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum HazardKind {
    DropSchema,
    DropTable,
    DropColumn,
    DropSequence,
    DropType,
    AlterColumnType,
    RestartSequence,
    ExposeRows,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[display("{kind} at {path}")]
pub struct Hazard {
    pub kind: HazardKind,
    pub path: String,
}

// --- [RENAMES]

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(with = "BTreeMap<String, Renamed>", extend("propertyNames" = { "pattern": r#"^(?:[^"(]|"[^"]*")*\."# })))]
#[serde(try_from = "BTreeMap<String, Renamed>")]
pub struct Renames(BTreeMap<String, Renamed>);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged, deny_unknown_fields)]
pub enum Renamed {
    Same(String),
    Converted { to: String, up: String, down: String },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidRenames {
    #[error("`{former}` becomes `{target}`, which gets another name itself. Lead both to the last name")]
    Chained { former: String, target: String },
    #[error("`{0}` stands in no schema, as an object does that a plan prints")]
    Unqualified(String),
}

impl Renames {
    #[must_use]
    pub const fn new() -> Self { Self(BTreeMap::new()) }

    pub fn pairs(&self) -> impl Iterator<Item = (&str, &Renamed)> { self.0.iter().map(|(former, renamed)| (former.as_str(), renamed)) }

    #[must_use]
    pub fn target(&self, former: &str) -> Option<String> { self.0.get(former)?.path(former) }
}

impl TryFrom<BTreeMap<String, Renamed>> for Renames {
    type Error = InvalidRenames;

    fn try_from(declared: BTreeMap<String, Renamed>) -> Result<Self, InvalidRenames> {
        let invalid = declared.iter().find_map(|(former, renamed)| match renamed.path(former) {
            Some(target) => declared.contains_key(&target).then(|| InvalidRenames::Chained { former: former.clone(), target }),
            None => Some(InvalidRenames::Unqualified(former.clone())),
        });
        invalid.map_or(Ok(Self(declared)), Err)
    }
}

impl Renamed {
    #[must_use]
    pub fn path(&self, former: &str) -> Option<String> {
        let (Self::Same(to) | Self::Converted { to, .. }) = self;
        let [parent, _, arguments] = split_path(former)?;
        Some(split_path(to).map_or_else(|| format!("{parent}.{to}{arguments}"), |_| format!("{to}{arguments}")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn split_path(path: &str) -> Option<[&str; 3]> {
    let unquoted = |wanted: char| {
        let positions = path.char_indices().scan(false, move |is_quoted, (at, character)| {
            *is_quoted ^= character == '"';
            Some((!*is_quoted && character == wanted).then_some(at))
        });
        positions.flatten()
    };
    let (qualified, arguments) = path.split_at_checked(unquoted('(').next().unwrap_or(path.len()))?;
    let (parent, name) = qualified.split_at_checked(unquoted('.').take_while(|&at| at < qualified.len()).last()?)?;
    Some([parent, name.strip_prefix('.')?, arguments])
}
