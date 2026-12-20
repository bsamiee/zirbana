use core::net::IpAddr;
use core::num::NonZero;

use bytesize::MIB;
use itertools::Itertools;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use uuid::Uuid;
use zirbana_document::provider::hostinger::Vps;
use zirbana_document::wire::read;

use super::{AllocationError, Instance, PowerState};
use crate::account::Provider;
use crate::capacity::Hardware;
use crate::capacity::hostinger::identify_plan;
use crate::error::{Call, VendorsError, sdk};
use crate::http::{client, requested, response};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct VpsClient {
    http: Client,
    endpoint: Url,
    authorization: HeaderValue,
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
    pub item_price_id: &'input str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_method_id: Option<NonZero<u64>>,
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
pub fn ownership_hostname(identity: Uuid) -> String { format!("z-{}", identity.simple()) }

impl VpsClient {
    pub fn connect(token: &str) -> Result<Self, VendorsError> {
        Self::with_endpoint(client()?, Url::parse("https://developers.hostinger.com/api/").map_err(sdk(Provider::Hostinger, "decode Hostinger API endpoint"))?, token)
    }

    pub fn with_endpoint(http: Client, endpoint: Url, token: &str) -> Result<Self, VendorsError> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}")).map_err(sdk(Provider::Hostinger, "encode authorization"))?;
        authorization.set_sensitive(true);
        (!endpoint.cannot_be_a_base() && endpoint.host().is_some())
            .then_some(Self { http, endpoint, authorization })
            .ok_or_else(|| sdk(Provider::Hostinger, "bind the API endpoint")("the endpoint must be a base URL"))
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
            PurchaseIdentity::Subscription(key) => (key, |server: &VirtualMachine, key: &str| server.subscription_id.as_deref() == Some(key)),
            PurchaseIdentity::Hostname(key) => (key, |server: &VirtualMachine, key: &str| server.hostname.as_deref().is_some_and(|name| name.eq_ignore_ascii_case(key))),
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
        let size = identify_plan(self.request(Method::GET, ["billing", "v1", "catalog"]).query(&[("category", "VPS")]), &plan).await?;
        let public = server.ipv4.into_iter().chain(server.ipv6).flatten().filter_map(|interface| interface.address).unique().collect();
        let state = server.state.ok_or_else(|| sdk(Provider::Hostinger, "read the VPS state")(format!("VPS {id} did not report its state")))?;
        Ok(Instance {
            id: id.to_string(),
            power: match state.as_str() {
                "running" => PowerState::Running,
                "stopped" => PowerState::Stopped,
                "initial" => PowerState::Transitioning,
                _ => PowerState::Unknown,
            },
            state,
            region: region.to_string(),
            zone: None,
            size,
            hardware: Hardware {
                vcpus: server.cpus.filter(|&cpus| cpus > 0),
                memory_bytes: server.memory.filter(|&memory| memory > 0).and_then(|memory| memory.checked_mul(MIB)),
                ..Hardware::default()
            },
            public,
            private: Vec::new(),
        })
    }

    pub async fn purchase(&self, item_id: &str, payment_method: Option<NonZero<u64>>, setup: &VpsSetup<'_>) -> Result<PurchaseReceipt, AllocationError> {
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
            (None, None) => Err(AllocationError::Unconfirmed(sdk(Provider::Hostinger, "read the purchase receipt")("the provider omitted both the order and the VPS ID"))),
            (order, server) => Ok(PurchaseReceipt { order, server, pending_payment: status == StatusCode::ACCEPTED }),
        }
    }

    pub async fn setup(&self, id: NonZero<u64>, setup: &VpsSetup<'_>) -> Result<VirtualMachine, AllocationError> {
        let (_, server) = mutation::<VirtualMachine>(self.vm(Method::POST, id, &["setup"]).json(setup)).await?;
        (server.id == id).then_some(server).ok_or_else(|| AllocationError::Unconfirmed(sdk(Provider::Hostinger, "match the setup receipt")(format!("the response did not identify VPS {id}"))))
    }

    pub async fn rebuild(&self, id: NonZero<u64>, image: &Image<'_>) -> Result<Action, AllocationError> {
        mutation(self.vm(Method::POST, id, &["recreate"]).json(image)).await.map(|(_, action)| action)
    }

    pub async fn power(&self, id: NonZero<u64>, action: Power) -> Result<Action, AllocationError> {
        let command = match action {
            Power::Start => "start",
            Power::Stop => "stop",
            Power::Restart => "restart",
        };
        mutation(self.vm(Method::POST, id, &[command])).await.map(|(_, action)| action)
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

    pub async fn change_snapshot(&self, id: NonZero<u64>, action: SnapshotChange) -> Result<Action, AllocationError> {
        let request = match action {
            SnapshotChange::Replace => self.vm(Method::POST, id, &["snapshot"]),
            SnapshotChange::Restore => self.vm(Method::POST, id, &["snapshot", "restore"]),
            SnapshotChange::Remove => self.vm(Method::DELETE, id, &["snapshot"]),
        };
        mutation(request).await.map(|(_, action)| action)
    }

    pub async fn subscriptions(&self) -> Result<Vec<Subscription>, VendorsError> { requested(Provider::Hostinger, self.request(Method::GET, ["billing", "v1", "subscriptions"])).await }

    pub async fn estimate_upgrade(&self, subscription: &str, item_price_id: &str) -> Result<UpgradeEstimate, VendorsError> {
        #[derive(Serialize)]
        struct Estimate<'price> {
            item_price_id: &'price str,
        }

        requested(Provider::Hostinger, self.request(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade", "estimate"]).json(&Estimate { item_price_id })).await
    }

    pub async fn upgrade(&self, subscription: &str, upgrade: &Upgrade<'_>) -> Result<Order, AllocationError> {
        mutation(self.request(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade"]).json(upgrade)).await.map(|(_, order)| order)
    }

    pub async fn set_renewal(&self, subscription: &str, enabled: bool) -> Result<Subscription, AllocationError> {
        let (method, action) = match enabled {
            true => (Method::PATCH, "enable"),
            false => (Method::DELETE, "disable"),
        };
        let (_, updated) = mutation::<Subscription>(self.request(method, ["billing", "v1", "subscriptions", subscription, "auto-renewal", action])).await?;
        (updated.id == subscription && updated.is_auto_renewed == Some(enabled))
            .then_some(updated)
            .ok_or_else(|| AllocationError::Unconfirmed(sdk(Provider::Hostinger, "read the renewal receipt")(format!("the response did not confirm renewal state for {subscription}"))))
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

pub(super) async fn observe(spec: &Vps, id: &str, token: &str) -> Result<Instance, VendorsError> {
    VpsClient::connect(token)?.observe(id.parse().map_err(sdk(Provider::Hostinger, "decode the VPS ID"))?, spec.data_center).await
}

fn optional<T>(observed: Result<T, VendorsError>) -> Result<Option<T>, VendorsError> {
    match observed {
        Err(VendorsError::Answered { status: StatusCode::NOT_FOUND, .. }) => Ok(None),
        observed => observed.map(Some),
    }
}

async fn mutation<T: DeserializeOwned>(builder: RequestBuilder) -> Result<(StatusCode, T), AllocationError> {
    let (http, built) = builder.build_split();
    let request = built.map_err(sdk(Provider::Hostinger, "build the VPS request")).map_err(AllocationError::Rejected)?;
    let call = Call::request(Provider::Hostinger, request.url());
    let (status, bytes) = response(&call, http, request).await.map_err(AllocationError::Unconfirmed)?;
    match status {
        status if status.is_success() => read(&bytes).map(|value| (status, value)).map_err(|source| AllocationError::Unconfirmed(VendorsError::Undecoded { call, source })),
        status => {
            let error = VendorsError::Answered { call, status, body: String::from_utf8_lossy(&bytes).into_owned() };
            match status {
                StatusCode::BAD_REQUEST
                | StatusCode::UNAUTHORIZED
                | StatusCode::PAYMENT_REQUIRED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::UNPROCESSABLE_ENTITY
                | StatusCode::TOO_MANY_REQUESTS => Err(AllocationError::Rejected(error)),
                _ => Err(AllocationError::Unconfirmed(error)),
            }
        }
    }
}
