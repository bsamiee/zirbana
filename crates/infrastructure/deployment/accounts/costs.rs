use core::ops::Range;
use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use zirbana::names::VariableName;
use zirbana::provider::{ProviderLocation, ProviderName, ProviderScope, google::BillingExport};
use zirbana_accounts::aws::home_region;
use zirbana_accounts::{Location, Provider, azure, google};
use zirbana_costs::charges::google::Export;
use zirbana_costs::charges::{Billing, Statement};

use super::credentials::{Azure, Digitalocean, Google, Hostinger};
use super::{AccountError, Accounts};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BillingScope {
    #[serde(flatten)]
    pub account: BilledAccount,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(tag = "provider", rename_all = "kebab-case")]
pub enum BilledAccount {
    #[display("{}", Provider::Aws)]
    Aws { region: String },
    #[display("{}", Provider::Azure)]
    Azure { subscription: String },
    #[display("{}", Provider::Digitalocean)]
    Digitalocean,
    #[display("{}", Provider::Google)]
    Google { project: String, export: Option<BillingExport> },
    #[display("{}", Provider::Hostinger)]
    Hostinger,
}

impl BillingScope {
    pub(crate) fn of(ProviderScope { credential, location, .. }: ProviderScope<'_>, exports: &BTreeMap<ProviderName, BillingExport>) -> Option<Self> {
        let account = match location {
            ProviderLocation::Aws { region, .. } => BilledAccount::Aws { region: home_region(region) },
            ProviderLocation::Azure { subscription, .. } => BilledAccount::Azure { subscription: subscription.to_owned() },
            ProviderLocation::Digitalocean { .. } => BilledAccount::Digitalocean,
            ProviderLocation::Google { project, .. } => BilledAccount::Google { project: project.to_owned(), export: exports.get(project).cloned() },
            ProviderLocation::Hostinger { .. } => BilledAccount::Hostinger,
            ProviderLocation::Cloudflare { .. } | ProviderLocation::Incus { .. } | ProviderLocation::Neon { .. } | ProviderLocation::Netbird { .. } | ProviderLocation::Tailscale { .. } =>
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
            BilledAccount::Azure { subscription } => Box::new(azure::Subscription::new(accounts.client(Azure, Provider::Azure).await?, subscription, None, location)),
            BilledAccount::Digitalocean => Box::new(accounts.client(Digitalocean, Provider::Digitalocean).await?),
            BilledAccount::Google { project, export } => {
                let project = google::Project::new(accounts.client(Google, Provider::Google).await?, project, location);
                Box::new(Export { project, table: export.as_ref().map(ToString::to_string) })
            }
            BilledAccount::Hostinger => Box::new(accounts.client(Hostinger, Provider::Hostinger).await?),
        };
        Ok(account.statement(period, at).await)
    }
}
