use core::sync::atomic::{AtomicI64, Ordering};
use core::{error::Error, fmt, time::Duration};
use std::{collections::BTreeMap, io, sync::Arc};

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture};
use http::{Request, Uri, header::DATE};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use jiff::{SignedDuration, Timestamp, fmt::rfc2822::DateTimeParser};
use k8s_openapi::{ClusterResourceScope, NamespaceResourceScope};
use kube::client::{Body, ConfigExt, retry::RetryPolicy};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Api, Config, Resource};
use secrecy::{ExposeSecret, SecretString};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tower::retry::RetryLayer;
use tower::{BoxError, Layer, ServiceBuilder, ServiceExt, service_fn};

use crate::errors::KubernetesError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTION]

type Fence = Arc<dyn Fn() -> BoxFuture<'static, Result<(), Box<dyn Error + Send + Sync>>> + Send + Sync>;

trait ByteStream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> ByteStream for T {}

impl Connection for Box<dyn ByteStream> {
    fn connected(&self) -> Connected { Connected::new() }
}

#[derive(Clone, derive_more::Debug)]
#[debug("Cluster({server})")]
pub struct Cluster {
    server: Uri,
    connection: kube::Client,
    client: kube::Client,
    ahead: Arc<AtomicI64>,
}

impl Cluster {
    pub fn connect(mut config: Config) -> Result<Self, KubernetesError> {
        config.default_retry = false;
        Ok(Self::sending(config.cluster_url.clone(), kube::Client::try_from(config)?, None))
    }

    pub fn tunneled<Stream, Opening>(config: Config, open: impl Fn() -> Opening + Clone + Send + Sync + 'static) -> Result<Self, KubernetesError>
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

    pub fn fenced(self, fence: impl Fn() -> BoxFuture<'static, Result<(), Box<dyn Error + Send + Sync>>> + Send + Sync + 'static) -> Self {
        Self::sending(self.server, self.connection, Some(Arc::new(fence)))
    }

    pub const fn server(&self) -> &Uri { &self.server }
    pub const fn api(&self) -> &kube::Client { &self.client }

    pub fn namespace(&self, name: impl Into<String>, owner: Owner) -> Namespace { Namespace { cluster: self.clone(), name: name.into(), owner } }

    pub(crate) fn server_time(&self, local: Timestamp) -> Timestamp { local.checked_add(SignedDuration::from_millis(self.ahead.load(Ordering::Relaxed))).unwrap_or(local) }

    fn sending(server: Uri, connection: kube::Client, fence: Option<Fence>) -> Self {
        const ANSWERS_WITHIN: Duration = Duration::from_secs(90);
        let (sender, ahead) = (connection.clone(), Arc::<AtomicI64>::default());
        let measured = Arc::clone(&ahead);
        let once = service_fn(move |request: Request<Body>| {
            let is_change = !request.method().is_safe() || matches!(operation(&request), Some("attach" | "exec"));
            let limit = if operation(&request) == Some("log_stream") { Duration::MAX } else { ANSWERS_WITHIN };
            let passing = fence.as_ref().filter(|_| is_change).map(|fence| fence());
            let (sender, measured) = (sender.clone(), Arc::clone(&measured));
            async move {
                OptionFuture::from(passing).await.transpose().map_err(KubernetesError::Fenced)?;
                let answer = timeout(limit, sender.send(request)).await??;
                let date = answer.headers().get(DATE).and_then(|date| DateTimeParser::new().parse_timestamp(date.as_bytes()).ok());
                let ahead = date.and_then(|date| i64::try_from(date.duration_since(Timestamp::now()).as_millis()).ok());
                ahead.into_iter().for_each(|milliseconds| measured.store(milliseconds, Ordering::Relaxed));
                Ok::<_, BoxError>(answer)
            }
        });
        let repeating = RetryLayer::new(RetryPolicy::default()).layer(once.clone());
        let send = service_fn(move |request: Request<Body>| match operation(&request) {
            Some("attach" | "evict" | "exec") => once.clone().oneshot(request).left_future(),
            Some(_) | None => repeating.clone().oneshot(request).right_future(),
        });
        let client = kube::Client::new(send, connection.default_namespace());
        Self { server, connection, client, ahead }
    }
}

// --- [NAMESPACES]

pub trait Scope: Sized {
    fn objects<K: Resource<Scope = Self, DynamicType = ()>>(namespace: &Namespace) -> Api<K>;
}

impl Scope for NamespaceResourceScope {
    fn objects<K: Resource<Scope = Self, DynamicType = ()>>(namespace: &Namespace) -> Api<K> { Api::namespaced(namespace.cluster.client.clone(), &namespace.name) }
}

impl Scope for ClusterResourceScope {
    fn objects<K: Resource<Scope = Self, DynamicType = ()>>(namespace: &Namespace) -> Api<K> { Api::all(namespace.cluster.client.clone()) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Owner {
    pub mut(self) manager: String,
    pub mut(self) project: String,
}

impl Owner {
    const MANAGER: &str = "app.kubernetes.io/managed-by";
    const PROJECT: &str = "app.kubernetes.io/part-of";

    pub fn new(manager: impl Into<String>, project: impl Into<String>) -> Self { Self { manager: manager.into(), project: project.into() } }

    pub fn field_manager(&self) -> String { format!("{}:{}", self.manager, self.project) }
    pub fn labels(&self) -> BTreeMap<String, String> { [(Self::MANAGER, &self.manager), (Self::PROJECT, &self.project)].into_iter().map(|(key, value)| (key.to_owned(), value.clone())).collect() }
    pub fn owns(&self, labels: Option<&BTreeMap<String, String>>) -> bool { labels.and_then(Self::read).as_ref() == Some(self) }

    pub(crate) fn read(labels: &BTreeMap<String, String>) -> Option<Self> { Some(Self::new(labels.get(Self::MANAGER)?, labels.get(Self::PROJECT)?)) }
}

impl fmt::Display for Owner {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}={},{}={}", Self::MANAGER, self.manager, Self::PROJECT, self.project) }
}

#[derive(Debug, Clone)]
pub struct Namespace {
    pub mut(self) cluster: Cluster,
    pub mut(self) name: String,
    pub mut(self) owner: Owner,
}

impl Namespace {
    pub fn objects<K: Resource<Scope: Scope, DynamicType = ()>>(&self) -> Api<K> { K::Scope::objects(self) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn kubeconfig(text: &SecretString, context: Option<&str>) -> Result<Config, KubernetesError> {
    let options = KubeConfigOptions { context: context.map(str::to_owned), ..KubeConfigOptions::default() };
    Ok(Config::from_custom_kubeconfig(Kubeconfig::from_yaml(text.expose_secret())?, &options).await?)
}

fn operation(request: &Request<Body>) -> Option<&'static str> { request.extensions().get().copied() }
