use core::ops::Range;

use jiff::civil::Date;
use serde::Serialize;
use zirbana::machine::Capacity;
use zirbana::names::VariableName;
use zirbana_accounts::Provider;
use zirbana_accounts::aws::home_region;
use zirbana_costs::charges::{BillingAccount, Statement, aws, azure, digitalocean, google, hostinger};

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
    pub async fn statement(&self, scope: BillingScope<'_>, period: Range<Date>) -> Result<Statement, AccountError> {
        let account = match scope {
            BillingScope::Aws { credential, region } => BillingAccount::Aws(Box::new(aws::BillingAccount { config: self.scope(credential).aws(region, Provider::Aws).await? })),
            BillingScope::Azure { credential, subscription } =>
                BillingAccount::Azure(azure::BillingAccount { client: self.scope(credential).azure(Provider::Azure)?, subscription: subscription.to_owned() }),
            BillingScope::Digitalocean { credential } => BillingAccount::Digitalocean(digitalocean::BillingAccount { client: self.scope(credential).digitalocean(Provider::Digitalocean)? }),
            BillingScope::Google { credential, project } => BillingAccount::Google(google::BillingAccount { client: self.scope(credential).google(Provider::Google)?, project: project.to_owned() }),
            BillingScope::Hostinger { credential } => BillingAccount::Hostinger(hostinger::BillingAccount { client: self.scope(credential).hostinger(Provider::Hostinger)? }),
        };
        Ok(account.read(period).await?)
    }
}
