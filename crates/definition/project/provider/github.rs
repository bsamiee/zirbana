use core::fmt;
use core::str::FromStr;

use schemars::JsonSchema;
use serde::de::Unexpected;
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::{DeserializeAs, serde_as};

use crate::app::process::CronExpression;
use crate::decoding::Text;
use crate::errors::InvalidValue;
use crate::quantities::Duration;
use crate::reference::{Id, Kind};
use crate::schema::builder;

// --- [TYPES] ---------------------------------------------------------------------------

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
#[schemars(rename = "GitHubDelivery", description = "GitHub delivery settings. By default, use the Git repository's origin and default branch.")]
pub struct GitHub {
    #[schemars(description = "Environment deployed when a revision reaches the production branch.")]
    pub production: Id<{ Kind::Environment }>,
    #[schemars(description = "Repository owned by the named GitHub user or organization.")]
    pub repository: Option<Repository> = None,
    #[schemars(description = "Production branch, using the repository's default when omitted.")]
    #[serde_as(deserialize_as = "Option<Branch>")]
    pub branch: Option<String> = None,
    #[schemars(description = "Preview deployments for open pull requests and their expiration policy.")]
    pub preview: Option<PreviewPolicy> = None,
    #[schemars(description = "Cron schedule for GitHub Actions to inspect drift and expire previews.")]
    pub drift: Option<CronExpression> = None,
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

impl FromStr for Repository {
    type Err = InvalidValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (owner, name) = value.strip_suffix(".git").unwrap_or(value).split_once('/').ok_or_else(|| InvalidValue::new("a GitHub owner and repository", value))?;
        Ok(Self { owner: segment(owner.to_owned())?, name: segment(name.to_owned())? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewPolicy {
    #[schemars(description = "Named environment to use as the preview template.")]
    pub environment: Id<{ Kind::Environment }>,
    #[schemars(description = "Maximum lifetime from pull request creation.")]
    pub lifetime: Duration,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn valid_branch(branch: &str) -> bool { !branch.starts_with('-') && gix_validate::reference::branch_name(format!("refs/heads/{branch}").as_str().into()).is_ok() }

fn repository_name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> { segment(String::deserialize(deserializer)?).map_err(serde::de::Error::custom) }

fn segment(found: String) -> Result<String, InvalidValue> {
    let name = found.as_str();
    if !matches!(name, "" | "." | ".." | ".git") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')) {
        Ok(found)
    } else {
        Err(InvalidValue::new("one GitHub repository or owner name", found))
    }
}
