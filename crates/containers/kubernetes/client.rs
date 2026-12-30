use core::sync::atomic::{AtomicI64, Ordering};
use core::{error::Error, time::Duration};
use std::{collections::BTreeMap, io, sync::Arc};

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture};
use http::{HeaderMap, Request, Response, Uri, header::DATE};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use jiff::{SignedDuration, Timestamp, fmt::rfc2822::DateTimeParser};
use k8s_openapi::apimachinery::pkg::version::Info;
use k8s_openapi::{ClusterResourceScope, NamespaceResourceScope};
use kube::client::{Body, ConfigExt, retry::RetryPolicy};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Api, Config, Resource};
use secrecy::{ExposeSecret, SecretString};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Sleep, timeout};
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tower::retry::{Policy, RetryLayer};
use tower::{BoxError, Layer, ServiceBuilder, ServiceExt, service_fn};

use crate::errors::KubernetesError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTION]

#[derive(Debug, Clone)]
pub struct Access(Config);

impl Access {
    pub async fn kubeconfig(text: &SecretString, context: Option<&str>) -> Result<Self, KubernetesError> {
        let options = KubeConfigOptions { context: context.map(str::to_owned), ..KubeConfigOptions::default() };
        let mut config = Config::from_custom_kubeconfig(Kubeconfig::from_yaml(text.expose_secret())?, &options).await?;
        config.default_retry = false;
        Ok(Self(config))
    }

    #[must_use]
    pub const fn server(&self) -> &Uri { &self.0.cluster_url }

    #[must_use]
    pub fn namespace(&self) -> &str { &self.0.default_namespace }
}

trait ByteStream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> ByteStream for T {}

impl Connection for Box<dyn ByteStream> {
    fn connected(&self) -> Connected { Connected::new() }
}

#[derive(Clone)]
struct Repetition(RetryPolicy);

impl<Reply> Policy<Request<Body>, Response<Reply>, BoxError> for Repetition {
    type Future = Sleep;

    fn retry(&mut self, request: &mut Request<Body>, outcome: &mut Result<Response<Reply>, BoxError>) -> Option<Self::Future> { self.0.retry(request, outcome) }

    fn clone_request(&mut self, request: &Request<Body>) -> Option<Request<Body>> {
        match operation(request) {
            Some("attach" | "evict" | "exec") => None,
            _ => Policy::<_, Response<Reply>, BoxError>::clone_request(&mut self.0, request),
        }
    }
}

type Fence = Arc<dyn Fn() -> BoxFuture<'static, Result<(), Box<dyn Error + Send + Sync>>> + Send + Sync>;

#[derive(Debug, Clone, Default)]
struct Clock(Arc<AtomicI64>);

impl Clock {
    fn read(&self, answer: &HeaderMap) {
        let date = answer.get(DATE).and_then(|date| DateTimeParser::new().parse_timestamp(date.as_bytes()).ok());
        let ahead = date.and_then(|date| i64::try_from(date.duration_since(Timestamp::now()).as_millis()).ok());
        ahead.into_iter().for_each(|milliseconds| self.0.store(milliseconds, Ordering::Relaxed));
    }

    fn at(&self, local: Timestamp) -> Timestamp { local.checked_add(SignedDuration::from_millis(self.0.load(Ordering::Relaxed))).unwrap_or(local) }
}

#[derive(Clone, derive_more::Debug)]
#[debug("Cluster({server})")]
pub struct Cluster {
    server: Uri,
    connection: kube::Client,
    client: kube::Client,
    clock: Clock,
}

impl Cluster {
    pub fn connect(access: Access) -> Result<Self, KubernetesError> {
        let server = access.server().clone();
        Ok(Self::sending(server, kube::Client::try_from(access.0)?, None))
    }

    pub fn tunneled<Stream, Opening>(Access(config): Access, open: impl Fn() -> Opening + Clone + Send + Sync + 'static) -> Result<Self, KubernetesError>
    where
        Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static,
        Opening: Future<Output = io::Result<Stream>> + Send + 'static,
    {
        drop(aws_lc_rs::default_provider().install_default());
        let limit = config.connect_timeout.unwrap_or(Duration::MAX);
        let stream = service_fn(move |_: Uri| open().map(|opened| opened.map(|stream| TokioIo::new(Box::new(stream) as Box<dyn ByteStream>))).boxed());
        let secured = config.rustls_https_connector_with_connector(stream)?;
        let connector = service_fn(move |server: Uri| timeout(limit, secured.clone().oneshot(server)).map(|connected| connected?).boxed());
        let transport = Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).build::<_, Body>(connector);
        let service = ServiceBuilder::new().layer(config.base_uri_layer()).option_layer(config.auth_layer()?).layer(config.extra_headers_layer()?).map_err(BoxError::from).service(transport);
        Ok(Self::sending(config.cluster_url.clone(), kube::Client::new(service, config.default_namespace), None))
    }

    #[must_use]
    pub fn fenced(self, fence: impl Fn() -> BoxFuture<'static, Result<(), Box<dyn Error + Send + Sync>>> + Send + Sync + 'static) -> Self {
        Self::sending(self.server, self.connection, Some(Arc::new(fence)))
    }

    fn sending(server: Uri, connection: kube::Client, fence: Option<Fence>) -> Self {
        let (sender, clock) = (connection.clone(), Clock::default());
        let answered = clock.clone();
        let send = service_fn(move |request: Request<Body>| {
            let is_change = !request.method().is_safe() || matches!(operation(&request), Some("attach" | "exec"));
            let passing = fence.as_ref().filter(|_| is_change).map(|fence| fence());
            let (sender, answered) = (sender.clone(), answered.clone());
            async move {
                OptionFuture::from(passing).await.transpose().map_err(KubernetesError::Fenced)?;
                let answer = sender.send(request).await?;
                answered.read(answer.headers());
                Ok::<_, BoxError>(answer)
            }
        });
        let client = kube::Client::new(RetryLayer::new(Repetition(RetryPolicy::default())).layer(send), connection.default_namespace());
        Self { server, connection, client, clock }
    }

    #[must_use]
    pub const fn server(&self) -> &Uri { &self.server }

    #[must_use]
    pub const fn api(&self) -> &kube::Client { &self.client }

    pub(crate) fn server_time(&self, local: Timestamp) -> Timestamp { self.clock.at(local) }

    pub async fn version(&self) -> Result<Info, KubernetesError> { Ok(self.client.apiserver_version().await?) }

    #[must_use]
    pub fn namespace(&self, name: impl Into<String>, owner: Owner) -> Namespace { Namespace { cluster: self.clone(), name: name.into(), owner } }
}

// --- [NAMESPACES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
#[display("{}={manager},{}={project}", Self::MANAGER, Self::PROJECT)]
pub struct Owner {
    manager: String,
    project: String,
}

impl Owner {
    pub(crate) const MANAGER: &str = "app.kubernetes.io/managed-by";
    pub(crate) const PROJECT: &str = "app.kubernetes.io/part-of";

    pub fn new(manager: impl Into<String>, project: impl Into<String>) -> Result<Self, KubernetesError> { Ok(Self { manager: label(manager.into())?, project: label(project.into())? }) }

    pub(crate) fn read(labels: &BTreeMap<String, String>) -> Option<Self> { Self::new(labels.get(Self::MANAGER)?.clone(), labels.get(Self::PROJECT)?.clone()).ok() }

    #[must_use]
    pub fn manager(&self) -> &str { &self.manager }

    #[must_use]
    pub fn project(&self) -> &str { &self.project }

    #[must_use]
    pub fn field_manager(&self) -> String { format!("{}:{}", self.manager, self.project) }

    #[must_use]
    pub fn labels(&self) -> BTreeMap<String, String> { [(Self::MANAGER, &self.manager), (Self::PROJECT, &self.project)].into_iter().map(|(key, value)| (key.to_owned(), value.clone())).collect() }

    #[must_use]
    pub fn owns(&self, labels: Option<&BTreeMap<String, String>>) -> bool {
        labels.is_some_and(|labels| labels.get(Self::MANAGER) == Some(&self.manager) && labels.get(Self::PROJECT) == Some(&self.project))
    }
}

#[derive(Debug, Clone)]
pub struct Namespace {
    pub(crate) cluster: Cluster,
    pub(crate) name: String,
    pub(crate) owner: Owner,
}

impl Namespace {
    #[must_use]
    pub const fn cluster(&self) -> &Cluster { &self.cluster }

    #[must_use]
    pub fn name(&self) -> &str { &self.name }

    #[must_use]
    pub const fn owner(&self) -> &Owner { &self.owner }

    #[must_use]
    pub fn objects<K: Resource<Scope: Scope, DynamicType = ()>>(&self) -> Api<K> { K::Scope::objects(self) }
}

pub trait Scope: Sized {
    fn objects<K: Resource<Scope = Self, DynamicType = ()>>(namespace: &Namespace) -> Api<K>;
}

impl Scope for NamespaceResourceScope {
    fn objects<K: Resource<Scope = Self, DynamicType = ()>>(namespace: &Namespace) -> Api<K> { Api::namespaced(namespace.cluster.client.clone(), &namespace.name) }
}

impl Scope for ClusterResourceScope {
    fn objects<K: Resource<Scope = Self, DynamicType = ()>>(namespace: &Namespace) -> Api<K> { Api::all(namespace.cluster.client.clone()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn operation(request: &Request<Body>) -> Option<&'static str> { request.extensions().get().copied() }

fn label(value: String) -> Result<String, KubernetesError> {
    let is_edge = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_alphanumeric);
    let bytes = value.as_bytes();
    let is_label = bytes.len() <= 63 && is_edge(bytes.first()) && is_edge(bytes.last()) && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if is_label { Ok(value) } else { Err(KubernetesError::Label { value }) }
}
