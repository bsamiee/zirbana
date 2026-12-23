use core::fmt;
use core::str::FromStr;

use croner::parser::{CronParser, Seconds, Year};
use schemars::JsonSchema;
use serde::de::Unexpected;
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::{DeserializeAs, DeserializeFromStr, SerializeDisplay, serde_as};

use crate::contract::builder;
use crate::errors::{Refusal, Rule};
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

impl Delivery {
    pub(crate) fn targets(&self) -> impl Iterator<Item = (&Id<{ Kind::Environment }>, &'static [&'static str])> {
        let Self::GitHub(github) = self;
        core::iter::once((&github.production, ["github.delivery", "production"].as_slice()))
            .chain(github.preview.as_ref().map(|policy| (&policy.environment, ["github.delivery", "preview", "environment"].as_slice())))
    }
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
    #[serde_as(deserialize_as = "Option<Branch>")]
    pub branch: Option<String> = None,
    #[schemars(description = "Isolated deployments for open pull requests and when to retire them.")]
    pub preview: Option<PreviewPolicy> = None,
    #[schemars(description = "Cron schedule for GitHub Actions to inspect drift and expire previews.")]
    pub drift: Option<Cron5> = None,
    #[schemars(description = "GitHub Actions runner label for the workflow.")]
    #[serde_as(deserialize_as = "Option<Runner>")]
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
        let list_ok = |field: &str| !field.contains(',') || field.split(',').all(|entry| entry != "*");
        let weekday_ok = !weekday.split(',').any(|entry| {
            entry.split_once('/').map_or(entry, |(base, _)| base).split('-').any(|bound| bound.parse::<u16>().is_ok_and(|value| value > 6))
        });
        let supported = fields.next().is_none()
            && [minute, hour, day].into_iter().all(|field| field.bytes().all(ordinary))
            && [month, weekday].into_iter().all(named)
            && [minute, hour, day, month, weekday].into_iter().all(list_ok)
            && weekday_ok;
        supported.ok_or_else(refusal)?;
        let written = [minute, hour, day, month, weekday].join(" ");
        let cron = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).build().parse(&written).map_err(|_| refusal())?;
        let reachable = cron.pattern.is_dom_wildcard()
            || !cron.pattern.is_dow_wildcard()
            || cron.pattern.days.values().first().is_some_and(|&earliest| {
                cron.pattern.months.values().into_iter().any(|month_number| {
                    let limit = match month_number {
                        2 => 29,
                        4 | 6 | 9 | 11 => 30,
                        _ => 31,
                    };
                    earliest <= limit
                })
            });
        reachable.ok_or_else(refusal)?;
        Ok(Self(written))
    }
}

#[must_use]
pub fn valid_branch(branch: &str) -> bool {
    !branch.starts_with('-') && gix_validate::reference::branch_name(format!("refs/heads/{branch}").as_str().into()).is_ok()
}

struct Branch;

impl<'de> DeserializeAs<'de, String> for Branch {
    fn deserialize_as<D>(deserializer: D) -> Result<String, D::Error>
    where D: Deserializer<'de> {
        let found = <Text as DeserializeAs<'de, String>>::deserialize_as(deserializer)?;
        if valid_branch(&found) { Ok(found) } else { Err(serde::de::Error::invalid_value(Unexpected::Str(&found), &"a valid Git branch name")) }
    }
}

struct Runner;

impl<'de> DeserializeAs<'de, String> for Runner {
    fn deserialize_as<D>(deserializer: D) -> Result<String, D::Error>
    where D: Deserializer<'de> {
        let found = <Text as DeserializeAs<'de, String>>::deserialize_as(deserializer)?;
        if found.trim().is_empty() { Err(serde::de::Error::invalid_value(Unexpected::Str(&found), &"a non-empty GitHub Actions runner label")) } else { Ok(found) }
    }
}

fn repository_name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let found = String::deserialize(deserializer)?;
    let name = found.as_str();
    if !matches!(name, "" | "." | ".." | ".git") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')) {
        Ok(found)
    } else {
        Err(serde::de::Error::custom(Refusal::Value { rule: Rule::Repository, found }))
    }
}
