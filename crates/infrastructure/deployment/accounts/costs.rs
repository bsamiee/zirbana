use core::ops::Range;

use jiff::Timestamp;
use jiff::civil::Date;
use serde::Serialize;
use zirbana::machine::Capacity;
use zirbana::names::VariableName;
use zirbana_accounts::aws::home_region;
use zirbana_accounts::{Location, Provider, aws, azure, google};
use zirbana_costs::charges::google::Export;
use zirbana_costs::charges::{Billing, Statement};

use super::{AccountError, Accounts};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "provider", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum BillingScope<'account> {
    Aws { credential: Option<&'account VariableName>, region: &'static str },
    Azure { credential: Option<&'account VariableName>, subscription: &'account str },
    Digitalocean { credential: Option<&'account VariableName> },
    Google { credential: Option<&'account VariableName>, project: &'account str },
    Hostinger { credential: Option<&'account VariableName> },
}

impl<'account> BillingScope<'account> {
    #[must_use]
    pub fn of(capacity: &'account Capacity) -> Option<Self> {
        let credential = capacity.credential_scope();
        match capacity {
            Capacity::Aws(spec) => Some(Self::Aws { credential, region: home_region(&spec.region) }),
            Capacity::Azure(spec) => Some(Self::Azure { credential, subscription: &spec.subscription }),
            Capacity::Digitalocean(_) => Some(Self::Digitalocean { credential }),
            Capacity::Google(spec) => Some(Self::Google { credential, project: &spec.project }),
            Capacity::Hostinger(_) => Some(Self::Hostinger { credential }),
            Capacity::Ssh(_) | Capacity::Incus(_) => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub async fn statement(&self, scope: BillingScope<'_>, period: Range<Date>, at: Timestamp) -> Result<Statement, AccountError> {
        let anywhere = Location::default();
        let account: Box<dyn Billing> = match scope {
            BillingScope::Aws { credential, region } => {
                let config = self.scope(credential).aws(region, Provider::Aws).await?;
                Box::new(aws::Account::new(&config, anywhere))
            }
            BillingScope::Azure { credential, subscription } =>
                Box::new(azure::Subscription { client: self.scope(credential).azure(Provider::Azure)?, id: subscription.to_owned(), group: None, location: anywhere }),
            BillingScope::Digitalocean { credential } => Box::new(self.scope(credential).digitalocean(Provider::Digitalocean)?),
            BillingScope::Google { credential, project } => {
                let project = google::Project { client: self.scope(credential).google(Provider::Google)?, id: project.to_owned(), location: anywhere };
                Box::new(Export { project, table: None })
            }
            BillingScope::Hostinger { credential } => Box::new(self.scope(credential).hostinger(Provider::Hostinger)?),
        };
        Ok(account.statement(period, at).await?)
    }
}
