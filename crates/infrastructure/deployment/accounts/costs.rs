use core::ops::Range;
use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::civil::Date;
use serde::Serialize;
use zirbana::names::VariableName;
use zirbana::provider::{ProviderName, google::BillingExport};
use zirbana_accounts::aws::home_region;
use zirbana_accounts::{Location, Provider, azure, google};
use zirbana_costs::charges::google::Export;
use zirbana_costs::charges::{Billing, Statement};

use super::credentials::{Azure, Digitalocean, Google, Hostinger};
use super::{AccountError, Accounts, providers::Place};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct BillingScope {
    #[serde(flatten)]
    pub account: BilledAccount,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(tag = "provider", rename_all = "kebab-case")]
pub enum BilledAccount {
    Aws { region: String },
    Azure { subscription: String },
    Digitalocean,
    Google { project: String, export: Option<BillingExport> },
    Hostinger,
}

impl BillingScope {
    pub(crate) fn of(place: Place<'_>, credential: Option<&VariableName>, exports: &BTreeMap<ProviderName, BillingExport>) -> Option<Self> {
        let account = match place {
            Place::Aws { region, .. } | Place::AwsBuckets { region } => BilledAccount::Aws { region: home_region(region) },
            Place::Azure { subscription, .. } => BilledAccount::Azure { subscription: subscription.to_owned() },
            Place::Digitalocean { .. } => BilledAccount::Digitalocean,
            Place::Google { project, .. } => BilledAccount::Google { project: project.to_owned(), export: exports.get(project).cloned() },
            Place::Hostinger { .. } => BilledAccount::Hostinger,
            Place::Cloudflare { .. } | Place::CloudflareBuckets | Place::DigitaloceanSpaces { .. } | Place::Incus { .. } | Place::Neon { .. } | Place::Netbird { .. } | Place::Tailscale { .. } =>
                return None,
        };
        Some(Self { account, credential: credential.cloned() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub async fn statement(&self, scope: &BillingScope, period: Range<Date>, at: Timestamp) -> Result<Statement, AccountError> {
        let (accounts, location) = (self.scope(scope.credential.as_ref()), Location::default());
        let account: Box<dyn Billing> = match &scope.account {
            BilledAccount::Aws { region } => Box::new(accounts.aws(Some(region), Provider::Aws).await?),
            BilledAccount::Azure { subscription } => Box::new(azure::Subscription { client: accounts.client(Azure, Provider::Azure).await?, id: subscription.clone(), group: None, location }),
            BilledAccount::Digitalocean => Box::new(accounts.client(Digitalocean, Provider::Digitalocean).await?),
            BilledAccount::Google { project, export } => {
                let project = google::Project { client: accounts.client(Google, Provider::Google).await?, id: project.clone(), location };
                Box::new(Export { project, table: export.as_ref().map(ToString::to_string) })
            }
            BilledAccount::Hostinger => Box::new(accounts.client(Hostinger, Provider::Hostinger).await?),
        };
        Ok(account.statement(period, at).await)
    }
}
