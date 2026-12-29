use core::ops::Range;

use jiff::Timestamp;
use jiff::civil::Date;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::machine::Capacity;
use zirbana::names::VariableName;
use zirbana::provider::google::BillingExport;
use zirbana_accounts::aws::home_region;
use zirbana_accounts::{Location, Provider, azure, google};
use zirbana_costs::charges::google::Export;
use zirbana_costs::charges::{Billing, Statement};

use super::credentials::{Azure, Digitalocean, Google, Hostinger};
use super::{AccountError, Accounts};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct BillingScope<'account> {
    #[serde(flatten)]
    pub account: BilledAccount<'account>,
    pub credential: Option<&'account VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(tag = "provider", rename_all = "kebab-case")]
pub enum BilledAccount<'account> {
    Aws { region: String },
    Azure { subscription: &'account str },
    Digitalocean,
    Google { project: &'account str, export: Option<&'account BillingExport> },
    Hostinger,
}

impl<'account> BillingScope<'account> {
    #[must_use]
    pub fn of(capacity: &'account Capacity, environment: &'account Environment) -> Option<Self> {
        let account = match capacity {
            Capacity::Aws(spec) => BilledAccount::Aws { region: home_region(&spec.region) },
            Capacity::Azure(spec) => BilledAccount::Azure { subscription: &spec.subscription },
            Capacity::Digitalocean(_) => BilledAccount::Digitalocean,
            Capacity::Google(spec) => BilledAccount::Google { project: &spec.project, export: environment.billing_exports.get(&spec.project) },
            Capacity::Hostinger(_) => BilledAccount::Hostinger,
            Capacity::Ssh(_) | Capacity::Incus(_) => return None,
        };
        Some(Self { account, credential: capacity.credential_scope() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub async fn statement(&self, scope: &BillingScope<'_>, period: Range<Date>, at: Timestamp) -> Result<Statement, AccountError> {
        let (accounts, location) = (self.scope(scope.credential), Location::default());
        let account: Box<dyn Billing> = match &scope.account {
            BilledAccount::Aws { region } => Box::new(accounts.aws(Some(region), Provider::Aws).await?),
            BilledAccount::Azure { subscription } => Box::new(azure::Subscription { client: accounts.client(Azure, Provider::Azure).await?, id: (*subscription).to_owned(), group: None, location }),
            BilledAccount::Digitalocean => Box::new(accounts.client(Digitalocean, Provider::Digitalocean).await?),
            BilledAccount::Google { project, export } => {
                let project = google::Project { client: accounts.client(Google, Provider::Google).await?, id: (*project).to_owned(), location };
                Box::new(Export { project, table: export.map(ToString::to_string) })
            }
            BilledAccount::Hostinger => Box::new(accounts.client(Hostinger, Provider::Hostinger).await?),
        };
        Ok(account.statement(period, at).await?)
    }
}
