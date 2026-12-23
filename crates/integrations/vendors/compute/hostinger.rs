use core::net::IpAddr;
use core::num::NonZero;
use std::sync::Arc;

use bytesize::MIB;
use itertools::Itertools;
use oci_spec::image::Arch;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tokio::sync::OnceCell;
use uuid::Uuid;

use super::{Instance, PowerState};
use crate::account::Provider;
use crate::capacity::Hardware;
use crate::capacity::hostinger::{DataCenter, Plan};
use crate::errors::{VendorsError, sdk};
use crate::http::{client, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct VpsClient {
    http: Client,
    endpoint: Url,
    authorization: HeaderValue,
    plan_names: Arc<OnceCell<Vec<Plan>>>,
}

#[derive(Debug, Serialize)]
pub struct VpsSetup<'input> {
    #[serde(rename = "template_id")]
    pub template: NonZero<u64>,
    #[serde(rename = "data_center_id")]
    pub data_center: NonZero<u64>,
    pub hostname: &'input str,
    pub ssh_keys: &'input [&'input str],
    #[serde(rename = "post_install_script_id", skip_serializing_if = "Option::is_none")]
    pub post_install_script: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    pub id: Option<NonZero<u64>>,
    pub subscription_id: Option<String>,
    pub status: Option<String>,
    pub currency: Option<String>,
    pub total: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurchaseReceipt {
    pub order: Option<Order>,
    pub server: Option<NonZero<u64>>,
    pub pending_payment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<Uuid>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub setup_started: bool,
}

#[derive(Debug)]
pub enum PurchaseIdentity<'identity> {
    Server(NonZero<u64>),
    Subscription(&'identity str),
    Hostname(&'identity str),
}

#[derive(Debug, Clone, Deserialize)]
pub struct VirtualMachine {
    pub id: NonZero<u64>,
    pub state: Option<String>,
    pub plan: Option<String>,
    pub hostname: Option<String>,
    pub subscription_id: Option<String>,
    pub cpus: Option<u32>,
    pub memory: Option<u64>,
    pub disk: Option<u64>,
    pub data_center_id: Option<NonZero<u64>>,
    ipv4: Option<Vec<Address>>,
    ipv6: Option<Vec<Address>>,
}

#[derive(Debug, Clone, Deserialize)]
struct Address {
    address: Option<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub id: NonZero<u64>,
    pub name: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionPhase {
    Pending,
    Complete,
    Failed,
    Unknown,
}

impl Action {
    #[must_use]
    pub fn phase(&self) -> ActionPhase {
        match self.state.as_deref() {
            Some("success") => ActionPhase::Complete,
            Some("error") => ActionPhase::Failed,
            Some(_) => ActionPhase::Pending,
            None => ActionPhase::Unknown,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct OngoingAction {
    #[serde(rename = "data")]
    pub action: Option<Action>,
    pub actions_lock: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub enum Power {
    Start,
    Stop,
    Restart,
}

#[derive(Debug, Serialize)]
pub struct Image<'input> {
    #[serde(rename = "template_id")]
    pub template: NonZero<u64>,
    #[serde(rename = "post_install_script_id", skip_serializing_if = "Option::is_none")]
    pub post_install_script: Option<NonZero<u64>>,
    pub ssh_keys: &'input [&'input str],
}

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
pub struct Snapshot {
    pub id: NonZero<u64>,
    pub restore_time: Option<u64>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub created_at: Option<jiff::Timestamp>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub expires_at: Option<jiff::Timestamp>,
}

#[derive(Debug, Clone, Copy)]
pub enum SnapshotChange {
    Replace,
    Restore,
    Remove,
}

#[derive(Debug, Serialize)]
pub struct Upgrade<'input> {
    #[serde(rename = "item_price_id")]
    pub price: &'input str,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "payment_method_id")]
    pub payment_method: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpgradeEstimate {
    pub currency: String,
    pub subtotal: i64,
    pub discount: i64,
    pub tax: i64,
    pub total: i64,
    pub credits_applied: i64,
    pub amount_due: i64,
}

#[serde_as]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Subscription {
    pub id: String,
    pub name: Option<String>,
    pub status: Option<String>,
    pub billing_period: Option<u32>,
    pub billing_period_unit: Option<String>,
    pub currency_code: Option<String>,
    pub total_price: Option<i64>,
    pub renewal_price: Option<i64>,
    pub is_auto_renewed: Option<bool>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub created_at: Option<jiff::Timestamp>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub expires_at: Option<jiff::Timestamp>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub next_billing_at: Option<jiff::Timestamp>,
    pub upgrade_prices: Option<Vec<UpgradePrice>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UpgradePrice {
    pub item_price_id: Option<String>,
    pub price: Option<i64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub(super) fn ownership_hostname(identity: Uuid) -> String { format!("vm-{}", identity.simple()) }

fn owned_hostname(hostname: &str, attempt: Uuid) -> bool { hostname.eq_ignore_ascii_case(&ownership_hostname(attempt)) || hostname.eq_ignore_ascii_case(&format!("z-{}", attempt.simple())) }

impl VpsClient {
    pub fn connect(token: &str) -> Result<Self, VendorsError> {
        Self::with_endpoint(client()?, Url::parse("https://developers.hostinger.com/api/").map_err(sdk(Provider::Hostinger, "decode Hostinger API endpoint"))?, token)
    }

    pub fn with_endpoint(http: Client, endpoint: Url, token: &str) -> Result<Self, VendorsError> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}")).map_err(sdk(Provider::Hostinger, "encode authorization"))?;
        authorization.set_sensitive(true);
        (!endpoint.cannot_be_a_base() && endpoint.host().is_some())
            .then_some(Self { http, endpoint, authorization, plan_names: Arc::default() })
            .ok_or_else(|| sdk(Provider::Hostinger, "bind the API endpoint")("the endpoint must be a base URL"))
    }

    pub(crate) async fn catalog(&self) -> Result<Vec<Plan>, VendorsError> {
        requested(Provider::Hostinger, self.request(Method::GET, ["billing", "v1", "catalog"]).query(&[("category", "VPS")])).await
    }

    pub(crate) async fn data_centers(&self) -> Result<Vec<DataCenter>, VendorsError> { requested(Provider::Hostinger, self.request(Method::GET, ["vps", "v1", "data-centers"])).await }

    async fn plan_name(&self, observed: &str) -> Result<String, VendorsError> {
        let catalog = self.plan_names.get_or_try_init(async || self.catalog().await).await?;
        if catalog.iter().any(|plan| plan.id.as_deref() == Some(observed)) {
            return Ok(observed.to_owned());
        }
        catalog
            .iter()
            .filter(|plan| plan.name.as_deref() == Some(observed))
            .filter_map(|plan| plan.id.as_deref())
            .unique()
            .at_most_one()
            .map_err(|_| VendorsError::Ambiguous { provider: Provider::Hostinger, resource: format!("VPS plan {observed}") })?
            .map(str::to_owned)
            .ok_or_else(|| VendorsError::MissingOffering { provider: Provider::Hostinger, sku: observed.to_owned(), location: "the VPS billing catalog".to_owned() })
    }

    pub async fn list(&self) -> Result<Vec<VirtualMachine>, VendorsError> { requested(Provider::Hostinger, self.request(Method::GET, ["vps", "v1", "virtual-machines"])).await }

    pub async fn server(&self, id: NonZero<u64>) -> Result<Option<VirtualMachine>, VendorsError> {
        match optional::<VirtualMachine>(requested(Provider::Hostinger, self.vm(Method::GET, id, &[])).await)? {
            Some(server) if server.id != id => Err(sdk(Provider::Hostinger, "read the VPS ID")(format!("requested VPS {id}, received {}", server.id))),
            server => Ok(server),
        }
    }

    pub async fn recover(&self, identity: PurchaseIdentity<'_>) -> Result<Option<NonZero<u64>>, VendorsError> {
        let (key, matches): (&str, fn(&VirtualMachine, &str) -> bool) = match identity {
            PurchaseIdentity::Server(id) => return self.server(id).await.map(|vm| vm.map(|server| server.id)),
            PurchaseIdentity::Subscription(key) => (key, |server: &VirtualMachine, subscription: &str| server.subscription_id.as_deref() == Some(subscription)),
            PurchaseIdentity::Hostname(key) => (key, |server: &VirtualMachine, hostname: &str| server.hostname.as_deref().is_some_and(|name| name.eq_ignore_ascii_case(hostname))),
        };
        self.list()
            .await?
            .into_iter()
            .filter(|server| matches(server, key))
            .map(|server| server.id)
            .unique()
            .at_most_one()
            .map_err(|ids| sdk(Provider::Hostinger, "recover a VPS")(format!("{key} identifies VPS instances {}", ids.format(", "))))
    }

    pub async fn observe(&self, id: NonZero<u64>, data_center: Option<NonZero<u64>>) -> Result<Instance, VendorsError> {
        let server = self.server(id).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Hostinger, id: id.to_string() })?;
        let region = server.data_center_id.ok_or_else(|| sdk(Provider::Hostinger, "read the VPS location")(format!("VPS {id} did not report its data center")))?;
        match data_center {
            Some(expected) if expected != region => Err(sdk(Provider::Hostinger, "match the VPS data center")(format!("VPS {id} is in {region}, expected {expected}"))),
            _ => Ok(()),
        }?;
        let plan = server.plan.ok_or_else(|| sdk(Provider::Hostinger, "read the VPS plan")(format!("VPS {id} did not report its plan")))?;
        let size = self.plan_name(&plan).await?;
        let public = server.ipv4.into_iter().chain(server.ipv6).flatten().filter_map(|interface| interface.address).unique().collect();
        let state = server.state.ok_or_else(|| sdk(Provider::Hostinger, "read the VPS state")(format!("VPS {id} did not report its state")))?;
        let power = match state.as_str() {
            "running" => PowerState::Running,
            "stopped" => PowerState::Stopped,
            "suspended" => PowerState::Suspended,
            "initial" | "creating" | "starting" | "stopping" | "recreating" | "restoring" | "suspending" | "unsuspending" | "destroying" | "stopping_recovery" => PowerState::Transitioning,
            _ => PowerState::Unknown,
        };
        Ok(Instance {
            id: id.to_string(),
            state,
            power,
            region: region.to_string(),
            zone: None,
            size,
            hardware: Hardware {
                vcpus: server.cpus.filter(|&cpus| cpus > 0),
                memory_bytes: server.memory.filter(|&memory| memory > 0).and_then(|memory| memory.checked_mul(MIB)),
                architectures: vec![Arch::Amd64],
                ..Hardware::default()
            },
            public,
            private: Vec::new(),
        })
    }

    pub async fn purchase(&self, item_id: &str, payment_method: Option<NonZero<u64>>, setup: &VpsSetup<'_>, attempt: Uuid) -> Result<PurchaseReceipt, VendorsError> {
        #[derive(Serialize)]
        struct Purchase<'input> {
            item_id: &'input str,
            #[serde(skip_serializing_if = "Option::is_none")]
            payment_method_id: Option<NonZero<u64>>,
            setup: &'input VpsSetup<'input>,
        }

        #[derive(Deserialize)]
        struct PurchasedServer {
            id: Option<NonZero<u64>>,
        }

        #[derive(Deserialize)]
        struct Purchased {
            order: Option<Order>,
            virtual_machine: Option<PurchasedServer>,
        }

        let (status, outcome) = mutation::<Purchased>(self.request(Method::POST, ["vps", "v1", "virtual-machines"]).json(&Purchase { item_id, payment_method_id: payment_method, setup })).await?;
        let server = outcome.virtual_machine.and_then(|machine| machine.id);
        match (outcome.order, server) {
            (None, None) => Err(VendorsError::unconfirmed(sdk(Provider::Hostinger, "read the purchase receipt")("the provider omitted both the order and the VPS ID"))),
            (order, server) => {
                let pending_payment = status == StatusCode::ACCEPTED || server.is_none();
                Ok(PurchaseReceipt { order, server, pending_payment, attempt: Some(attempt), setup_started: !pending_payment })
            }
        }
    }

    pub(super) async fn purchase_status(&self, attempt: Uuid, prior: Option<&PurchaseReceipt>) -> Result<Option<PurchaseReceipt>, VendorsError> {
        let known = prior.and_then(|receipt| receipt.order.as_ref()?.subscription_id.as_deref());
        let selected = self.purchase_server(attempt, prior, known).await?;
        match (prior, selected) {
            (None, None) => Ok(None),
            (Some(prior), None) => Ok(Some(prior.clone())),
            (prior, Some(server)) => {
                let started = setup_claimed(&server, attempt);
                let ready = configured(&server, attempt);
                Ok(Some(PurchaseReceipt {
                    order: prior.and_then(|receipt| receipt.order.clone()),
                    server: Some(server.id),
                    pending_payment: prior.is_some_and(|receipt| receipt.pending_payment && !ready),
                    attempt: Some(attempt),
                    setup_started: prior.is_some_and(|receipt| receipt.setup_started) || started,
                }))
            }
        }
    }

    pub(super) async fn finish_setup(&self, attempt: Uuid, prior: &PurchaseReceipt, setup: &VpsSetup<'_>) -> Result<Option<PurchaseReceipt>, VendorsError> {
        let subscription = prior.order.as_ref().and_then(|order| order.subscription_id.as_deref());
        let Some(server) = self.purchase_server(attempt, Some(prior), subscription).await? else { return Ok(None) };
        if setup_claimed(&server, attempt) {
            return Ok(Some(PurchaseReceipt {
                server: Some(server.id),
                pending_payment: prior.pending_payment && !configured(&server, attempt),
                attempt: Some(attempt),
                setup_started: true,
                ..prior.clone()
            }));
        }
        let discovered = || (prior.server != Some(server.id)).then(|| PurchaseReceipt { server: Some(server.id), attempt: Some(attempt), ..prior.clone() });
        let Some(subscription) = subscription else { return Ok(discovered()) };
        if prior.setup_started || server.state.as_deref() != Some("initial") || server.subscription_id.as_deref() != Some(subscription) {
            return Ok(discovered());
        }
        let paid = self.subscriptions().await?;
        if !paid.iter().any(|held| held.id == subscription && held.status.as_deref().is_some_and(|state| state.eq_ignore_ascii_case("active"))) {
            return Ok(discovered());
        }
        let ready = match self.setup(server.id, setup).await {
            Ok(server) => server,
            Err(error) if !error.rejected() => match self.server(server.id).await {
                Ok(Some(current)) if setup_claimed(&current, attempt) => current,
                _ => return Err(error),
            },
            Err(error) => return Err(error),
        };
        Ok(Some(PurchaseReceipt {
            server: Some(server.id),
            pending_payment: prior.pending_payment && !configured(&ready, attempt),
            attempt: Some(attempt),
            setup_started: true,
            ..prior.clone()
        }))
    }

    async fn purchase_server(&self, attempt: Uuid, prior: Option<&PurchaseReceipt>, subscription: Option<&str>) -> Result<Option<VirtualMachine>, VendorsError> {
        let requested = prior.and_then(|receipt| receipt.server);
        let same = |server: &VirtualMachine| match subscription.zip(server.subscription_id.as_deref()) {
            Some((expected, actual)) => expected == actual,
            None => server.hostname.as_deref().is_some_and(|hostname| owned_hostname(hostname, attempt)) || Some(server.id) == requested,
        };
        match requested {
            Some(id) => self
                .server(id)
                .await?
                .map(|server| same(&server).then_some(server).ok_or_else(|| sdk(Provider::Hostinger, "recover the purchased VPS")(format!("{id} reports another subscription"))))
                .transpose(),
            None => self
                .list()
                .await?
                .into_iter()
                .filter(same)
                .unique_by(|server| server.id)
                .at_most_one()
                .map_err(|_| sdk(Provider::Hostinger, "recover the purchased VPS")(format!("{attempt} is associated with multiple VPS instances"))),
        }
    }

    pub async fn setup(&self, id: NonZero<u64>, setup: &VpsSetup<'_>) -> Result<VirtualMachine, VendorsError> {
        let (_, server) = mutation::<VirtualMachine>(self.vm(Method::POST, id, &["setup"]).json(setup)).await?;
        (server.id == id).then_some(server).ok_or_else(|| VendorsError::unconfirmed(sdk(Provider::Hostinger, "match the setup receipt")(format!("the response did not identify VPS {id}"))))
    }

    pub async fn rebuild(&self, id: NonZero<u64>, image: &Image<'_>) -> Result<Action, VendorsError> { mutation(self.vm(Method::POST, id, &["recreate"]).json(image)).await.map(|(_, action)| action) }

    pub async fn power(&self, id: NonZero<u64>, action: Power) -> Result<Action, VendorsError> {
        let command = match action {
            Power::Start => "start",
            Power::Stop => "stop",
            Power::Restart => "restart",
        };
        mutation(self.vm(Method::POST, id, &[command])).await.map(|(_, receipt)| receipt)
    }

    pub async fn action(&self, id: NonZero<u64>, action: NonZero<u64>) -> Result<Option<Action>, VendorsError> {
        optional(requested(Provider::Hostinger, self.vm(Method::GET, id, &["actions", &action.to_string()])).await)?
            .map(|observed: Action| {
                let received = observed.id;
                (received == action).then_some(observed).ok_or_else(|| sdk(Provider::Hostinger, "match the VPS action")(format!("requested action {action} for VPS {id}, received {received}")))
            })
            .transpose()
    }

    pub async fn ongoing_action(&self, id: NonZero<u64>) -> Result<OngoingAction, VendorsError> { requested(Provider::Hostinger, self.vm(Method::GET, id, &["ongoing-action"])).await }

    pub async fn snapshot(&self, id: NonZero<u64>) -> Result<Option<Snapshot>, VendorsError> { optional(requested(Provider::Hostinger, self.vm(Method::GET, id, &["snapshot"])).await) }

    pub async fn change_snapshot(&self, id: NonZero<u64>, action: SnapshotChange) -> Result<Action, VendorsError> {
        let request = match action {
            SnapshotChange::Replace => self.vm(Method::POST, id, &["snapshot"]),
            SnapshotChange::Restore => self.vm(Method::POST, id, &["snapshot", "restore"]),
            SnapshotChange::Remove => self.vm(Method::DELETE, id, &["snapshot"]),
        };
        mutation(request).await.map(|(_, receipt)| receipt)
    }

    pub async fn subscriptions(&self) -> Result<Vec<Subscription>, VendorsError> { requested(Provider::Hostinger, self.request(Method::GET, ["billing", "v1", "subscriptions"])).await }

    pub async fn estimate_upgrade(&self, subscription: &str, item_price_id: &str) -> Result<UpgradeEstimate, VendorsError> {
        #[derive(Serialize)]
        struct Estimate<'price> {
            item_price_id: &'price str,
        }

        requested(Provider::Hostinger, self.request(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade", "estimate"]).json(&Estimate { item_price_id })).await
    }

    pub async fn upgrade(&self, subscription: &str, upgrade: &Upgrade<'_>) -> Result<Order, VendorsError> {
        mutation(self.request(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade"]).json(upgrade)).await.map(|(_, order)| order)
    }

    pub async fn set_renewal(&self, subscription: &str, enabled: bool) -> Result<Subscription, VendorsError> {
        let (method, action) = if enabled { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        let (_, updated) = mutation::<Subscription>(self.request(method, ["billing", "v1", "subscriptions", subscription, "auto-renewal", action])).await?;
        (updated.id == subscription && updated.is_auto_renewed == Some(enabled))
            .then_some(updated)
            .ok_or_else(|| VendorsError::unconfirmed(sdk(Provider::Hostinger, "read the renewal receipt")(format!("the response did not confirm renewal state for {subscription}"))))
    }

    #[expect(clippy::expect_used, reason = "The client constructor only accepts URLs that support path segments")]
    fn request<'path>(&self, method: Method, segments: impl IntoIterator<Item = &'path str>) -> RequestBuilder {
        let mut endpoint = self.endpoint.clone();
        endpoint.path_segments_mut().expect("base URL").pop_if_empty().extend(segments);
        self.http.request(method, endpoint).header(AUTHORIZATION, self.authorization.clone())
    }

    fn vm(&self, method: Method, id: NonZero<u64>, suffix: &[&str]) -> RequestBuilder {
        self.request(method, ["vps", "v1", "virtual-machines", &id.to_string()].into_iter().chain(suffix.iter().copied()))
    }
}

fn setup_claimed(server: &VirtualMachine, attempt: Uuid) -> bool { server.hostname.as_deref().is_some_and(|hostname| owned_hostname(hostname, attempt)) }

fn configured(server: &VirtualMachine, attempt: Uuid) -> bool { setup_claimed(server, attempt) && matches!(server.state.as_deref(), Some("running" | "stopped")) }

fn optional<T>(observed: Result<T, VendorsError>) -> Result<Option<T>, VendorsError> {
    match observed {
        Err(VendorsError::Answered { status: StatusCode::NOT_FOUND, .. }) => Ok(None),
        observed => observed.map(Some),
    }
}

async fn mutation<T: DeserializeOwned>(builder: RequestBuilder) -> Result<(StatusCode, T), VendorsError> { crate::http::mutation(Provider::Hostinger, builder).await }
