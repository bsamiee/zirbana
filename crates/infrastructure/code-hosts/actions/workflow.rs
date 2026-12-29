use core::{fmt, iter};
use std::collections::BTreeMap;

use serde::{Serialize, Serializer};
use serde_json::Value;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXPRESSIONS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display, derive_more::From)]
pub struct Expression(String);

impl Expression {
    #[must_use]
    pub fn literal(text: &str) -> Self { Self(format!("'{}'", text.replace('\'', "''"))) }

    #[must_use]
    pub fn variable(name: &str) -> Self { Self(format!("vars.{name}")) }

    #[must_use]
    pub fn secret(name: &str) -> Self { Self(format!("secrets.{name}")) }

    #[must_use]
    pub fn or(&self, fallback: &Self) -> Self { Self(format!("({self} || {fallback})")) }

    #[must_use]
    pub fn is_set(&self) -> Self { Self(format!("{self} != ''")) }

    #[must_use]
    pub fn embedded(&self) -> String { format!("${{{{ {self} }}}}") }
}

impl Serialize for Expression {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(&self.embedded()) }
}

// --- [WORKFLOWS]

#[derive(Debug, Clone, Serialize)]
pub struct Workflow {
    pub name: String,
    pub on: BTreeMap<String, Value>,
    pub permissions: BTreeMap<String, Access> = BTreeMap::new(),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<Concurrency> = None,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String> = BTreeMap::new(),
    pub jobs: BTreeMap<String, Job>,
    #[serde(flatten)]
    pub other: BTreeMap<String, Value> = BTreeMap::new(),
}

impl fmt::Display for Workflow {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "{}", serde_json::to_string_pretty(self).map_err(|_| fmt::Error)?) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Read,
    Write,
}

#[derive(Debug, Clone, Serialize)]
pub struct Concurrency {
    pub group: String,
    #[serde(flatten)]
    pub waiting: Waiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Waiting {
    Queue(Queue),
    CancelInProgress(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Queue {
    Single,
    Max,
}

// --- [JOBS]

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct Job {
    #[serde(rename = "if", skip_serializing_if = "Option::is_none")]
    pub condition: Option<Expression> = None,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String> = Vec::new(),
    pub runs_on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<Environment> = None,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub permissions: BTreeMap<String, Access> = BTreeMap::new(),
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, String> = BTreeMap::new(),
    pub steps: Vec<Step>,
    #[serde(flatten)]
    pub other: BTreeMap<String, Value> = BTreeMap::new(),
}

#[derive(Debug, Clone, Serialize)]
pub struct Environment {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String> = None,
    pub deployment: bool = true,
}

// --- [STEPS]

#[derive(Debug, Clone, Serialize)]
pub struct Step {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String> = None,
    #[serde(rename = "if", skip_serializing_if = "Option::is_none")]
    pub condition: Option<Expression> = None,
    #[serde(flatten)]
    pub work: Work,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String> = BTreeMap::new(),
    #[serde(flatten)]
    pub other: BTreeMap<String, Value> = BTreeMap::new(),
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Work {
    Run {
        run: String,
        shell: String,
    },
    Uses {
        uses: String,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        with: BTreeMap<String, String>,
    },
}

impl Step {
    #[must_use]
    pub fn run(script: String) -> Self { Self { work: Work::Run { run: script, shell: "bash".to_owned() }, .. } }

    #[must_use]
    pub fn uses<'input>(action: &str, inputs: impl IntoIterator<Item = (&'input str, String)>) -> Self {
        Self { work: Work::Uses { uses: action.to_owned(), with: inputs.into_iter().map(|(name, value)| (name.to_owned(), value)).collect() }, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn escape_pattern(name: &str) -> String { name.chars().flat_map(|letter| iter::chain(matches!(letter, '\\' | '*' | '?' | '+' | '[' | ']' | '!').then_some('\\'), [letter])).collect() }
