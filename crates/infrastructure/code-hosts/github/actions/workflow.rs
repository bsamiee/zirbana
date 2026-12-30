use core::ops::{BitAnd, BitOr, Not};
use core::{fmt, iter};
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Serialize, Serializer};
use serde_json::Value;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXPRESSIONS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub struct Expression(String);

impl Expression {
    #[must_use]
    pub fn literal(text: &str) -> Self { Self(format!("'{}'", text.replace('\'', "''"))) }

    #[must_use]
    pub fn context(property: &str) -> Self { Self(property.to_owned()) }

    #[must_use]
    pub fn variable(name: &str) -> Self { Self(format!("vars.{name}")) }

    #[must_use]
    pub fn secret(name: &str) -> Self { Self(format!("secrets.{name}")) }

    #[must_use]
    pub fn call(function: &str, arguments: impl IntoIterator<Item = Self>) -> Self { Self(format!("{function}({})", arguments.into_iter().format(", "))) }

    #[must_use]
    pub fn equals(&self, value: &Self) -> Self { Self(format!("{self} == {value}")) }

    #[must_use]
    pub fn differs(&self, value: &Self) -> Self { Self(format!("{self} != {value}")) }

    #[must_use]
    pub fn is_set(&self) -> Self { self.differs(&Self::literal("")) }

    #[must_use]
    pub fn embedded(&self) -> String { format!("${{{{ {self} }}}}") }
}

impl BitAnd for Expression {
    type Output = Self;

    fn bitand(self, other: Self) -> Self { Self(format!("({self} && {other})")) }
}

impl BitOr for Expression {
    type Output = Self;

    fn bitor(self, other: Self) -> Self { Self(format!("({self} || {other})")) }
}

impl Not for Expression {
    type Output = Self;

    fn not(self) -> Self { Self(format!("!({self})")) }
}

impl Serialize for Expression {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(&self.embedded()) }
}

// --- [WORKFLOWS]

#[derive(Debug, Clone, Serialize)]
pub struct Workflow {
    pub name: String,
    pub on: Triggers,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Concurrency {
    pub group: String,
    #[serde(flatten)]
    pub queue: Queue = Queue::Single,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queue {
    Single,
    Max,
    CancelInProgress,
}

impl Serialize for Queue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map([match self {
            Self::Single => ("queue", Value::from("single")),
            Self::Max => ("queue", Value::from("max")),
            Self::CancelInProgress => ("cancel-in-progress", Value::from(true)),
        }])
    }
}

// --- [TRIGGERS]

#[derive(Debug, Clone, Serialize)]
pub struct Triggers {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push: Option<Filter> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<Filter> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_request_target: Option<Filter> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_group: Option<Filter> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_dispatch: Option<Dispatch> = None,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub schedule: Vec<Schedule> = Vec::new(),
    #[serde(flatten)]
    pub other: BTreeMap<String, Value> = BTreeMap::new(),
}

#[derive(Debug, Clone, Serialize)]
pub struct Filter {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<String> = Vec::new(),
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String> = Vec::new(),
    #[serde(flatten)]
    pub other: BTreeMap<String, Value> = BTreeMap::new(),
}

#[derive(Debug, Clone, Serialize)]
pub struct Dispatch {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, Input> = BTreeMap::new(),
}

#[derive(Debug, Clone, Serialize)]
pub struct Input {
    #[serde(flatten)]
    pub kind: InputType = InputType::String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String> = None,
    pub required: bool = false,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum InputType {
    String,
    Boolean,
    Number,
    Environment,
    Choice { options: Vec<String> },
}

#[derive(Debug, Clone, Serialize)]
pub struct Schedule {
    pub cron: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String> = None,
}

// --- [JOBS]

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct Job {
    #[serde(rename = "if", skip_serializing_if = "Option::is_none")]
    pub condition: Option<Expression> = None,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String> = Vec::new(),
    pub runs_on: Runner,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<Environment> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<Concurrency> = None,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub permissions: BTreeMap<String, Access> = BTreeMap::new(),
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String> = BTreeMap::new(),
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, Expression> = BTreeMap::new(),
    pub steps: Vec<Step>,
    #[serde(flatten)]
    pub other: BTreeMap<String, Value> = BTreeMap::new(),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Runner {
    Labels(NEVec<String>),
    Group {
        group: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
    },
}

impl From<&str> for Runner {
    fn from(label: &str) -> Self { Self::Labels(NEVec::new(label.to_owned())) }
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
