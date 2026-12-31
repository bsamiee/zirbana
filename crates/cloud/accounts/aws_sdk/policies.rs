use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::{OneOrMany, formats::PreferMany, serde_as};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Effect {
    #[default]
    Allow,
    Deny,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Statement {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    pub effect: Effect,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_principal: Option<Value>,
    #[serde_as(as = "OneOrMany<_, PreferMany>")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub action: Vec<String>,
    #[serde_as(as = "OneOrMany<_, PreferMany>")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<Value>,
    #[serde(flatten)]
    pub others: Map<String, Value>,
}

impl Statement {
    pub fn names_everyone(&self) -> bool { self.not_principal.is_some() || self.principal.as_ref().is_some_and(|principal| is_everyone(principal, |_| true)) }

    pub fn covers_everyone(&self) -> bool { self.principal.as_ref().is_some_and(|principal| is_everyone(principal, |kind| kind == "AWS")) }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Policy {
    #[serde_as(as = "OneOrMany<_, PreferMany>")]
    pub statement: Vec<Statement>,
    #[serde(flatten)]
    pub others: Map<String, Value>,
}

impl From<Vec<Statement>> for Policy {
    fn from(statement: Vec<Statement>) -> Self { Self { statement, others: Map::from_iter([("Version".to_owned(), "2012-10-17".into())]) } }
}

impl Policy {
    pub fn admits_everyone(&self) -> bool { self.statement.iter().any(|statement| statement.effect == Effect::Allow && statement.names_everyone()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_everyone(principal: &Value, is_counted: fn(&str) -> bool) -> bool {
    match principal {
        Value::String(name) => name == "*",
        Value::Array(names) => names.iter().any(|name| is_everyone(name, is_counted)),
        Value::Object(kinds) => kinds.iter().any(|(kind, names)| is_counted(kind) && is_everyone(names, is_counted)),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}
