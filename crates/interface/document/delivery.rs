use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::contract::builder;
use crate::identity::{Id, Kind};
use crate::measure::Duration;
use crate::wire::Text;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub enum Delivery {
    #[serde(rename = "github.delivery")]
    #[schemars(transform = builder(&["production"]))]
    GitHub(GitHubDelivery),
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "GitHub delivery settings. An omitted repository and branch use the repository origin and its default branch.")]
pub struct GitHubDelivery {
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
    #[serde_as(deserialize_as = "Option<Text>")]
    pub drift: Option<String> = None,
    #[schemars(description = "GitHub Actions runner label for the workflow.")]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub runner: Option<String> = None,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    #[serde_as(deserialize_as = "Text")]
    pub owner: String,
    #[serde_as(deserialize_as = "Text")]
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
