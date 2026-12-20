use core::fmt;
use core::str::FromStr;

use croner::parser::{CronParser, Seconds, Year};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay, serde_as};

use crate::contract::builder;
use crate::error::{Refusal, Rule};
use crate::identity::{Id, Kind};
use crate::measure::Duration;
use crate::wire::Text;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub enum Delivery {
    #[serde(rename = "github.delivery")]
    #[schemars(transform = builder(&["production"]))]
    GitHub(GitHub),
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "GitHubDelivery", description = "GitHub delivery settings. An omitted repository and branch use the repository origin and its default branch.")]
pub struct GitHub {
    #[schemars(description = "Environment to promote after a revision reaches the production branch.")]
    pub production: Id<{ Kind::Environment }>,
    #[schemars(description = "Repository owned by the named GitHub user or organization.")]
    pub repository: Option<Repository> = None,
    #[schemars(description = "Production branch, using the repository's default when omitted.")]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub branch: Option<String> = None,
    #[schemars(description = "Isolated deployments for open pull requests and when to retire them.")]
    pub preview: Option<PreviewPolicy> = None,
    #[schemars(description = "Cron schedule for GitHub Actions to inspect drift and expire previews.")]
    pub drift: Option<Cron5> = None,
    #[schemars(description = "GitHub Actions runner label for the workflow.")]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub runner: Option<String> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    #[serde(deserialize_with = "repository_name")]
    pub owner: String,
    #[serde(deserialize_with = "repository_name")]
    pub name: String,
}

impl fmt::Display for Repository {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}/{}", self.owner, self.name) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewPolicy {
    #[schemars(description = "Named environment to use as the preview template.")]
    pub environment: Id<{ Kind::Environment }>,
    #[schemars(description = "Maximum lifetime from pull request creation.")]
    pub lifetime: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", description = "A five-field GitHub Actions cron expression.")]
pub struct Cron5(String);

impl AsRef<str> for Cron5 {
    fn as_ref(&self) -> &str { &self.0 }
}

impl FromStr for Cron5 {
    type Err = Refusal;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refusal = || Refusal::Value { rule: Rule::Cron, found: text.to_owned() };
        let mut fields = text.split_ascii_whitespace();
        let [minute, hour, day, month, weekday] = fields.next_chunk().map_err(|_| refusal())?;
        let ordinary = |byte| matches!(byte, b'0'..=b'9' | b'*' | b',' | b'-' | b'/');
        let named = |field: &str| {
            field.bytes().all(|byte| ordinary(byte) || byte.is_ascii_alphabetic())
                && field.split(|character: char| !character.is_ascii_alphabetic()).filter(|word| !word.is_empty()).all(|word| word.len() == 3)
        };
        let supported = fields.next().is_none() && [minute, hour, day].into_iter().all(|field| field.bytes().all(ordinary)) && [month, weekday].into_iter().all(named);
        supported.ok_or_else(refusal)?;
        let written = [minute, hour, day, month, weekday].join(" ");
        CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).build().parse(&written).map_err(|_| refusal())?;
        Ok(Self(written))
    }
}

fn repository_name<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let found = String::deserialize(deserializer)?;
    match found.as_str() {
        "." | ".." | "" => Err(serde::de::Error::custom(Refusal::Value { rule: Rule::Repository, found })),
        name if name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')) => Ok(found),
        _ => Err(serde::de::Error::custom(Refusal::Value { rule: Rule::Repository, found })),
    }
}
