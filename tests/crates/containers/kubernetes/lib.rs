#![feature(default_field_values)]

use core::error::Error;
use core::future::ready;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use futures::FutureExt;
use ipnet::Ipv4Net;
use k8s_openapi::api::core::v1::{Container, HostPathVolumeSource, Pod, PodSpec, PodTemplateSpec, Toleration, Volume, VolumeMount};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::PostParams;
use kube::runtime::wait::{Condition, await_condition};
use kube::{Api, ResourceExt};
use nonempty_collections::nev;
use secrecy::SecretString;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;
use zirbana_docker_tests::{Launch, Network, SystemContainer, machine_image, prepare};
use zirbana_faults::Failpoint;
use zirbana_kubernetes::nodes::Readiness;
use zirbana_kubernetes::objects::Object;
use zirbana_kubernetes::program::{Listener, Program, Workload};
use zirbana_kubernetes::versions::Version;
use zirbana_kubernetes::{Cluster, Config, KubernetesError, Namespace, Owner, kubeconfig};
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::Stop;

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(8080).unwrap();
pub const FOLDER: &str = "/srv/pods";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SharedCluster {
    pub cluster: Cluster,
    image: PinnedImage,
    tools: PinnedImage,
    network: String,
    login: Config,
}

impl SharedCluster {
    pub async fn of_this_run() -> Result<Self, Box<dyn Error + Send + Sync>> {
        let server = prepare("kubernetes", include_str!("cluster.sh"), [machine_image()?, zirbana_docker_tests::Volume::K3s.prepare()?, zirbana_docker_tests::image("debian")?])?;
        let (network, image, tools, login) = serde_path_to_error::deserialize::<_, (_, _, _, Value)>(&mut serde_json::Deserializer::from_str(&server))?;
        let login = kubeconfig(&SecretString::from(login.to_string()), None).await?;
        Ok(Self { cluster: Cluster::connect(login.clone())?, image, tools, network, login })
    }

    pub async fn with_namespace(purpose: &str) -> Result<(Self, Namespace), Box<dyn Error + Send + Sync>> {
        let shared = Self::of_this_run().await?;
        let namespace = shared.namespace(purpose).await?;
        Ok((shared, namespace))
    }

    pub fn address(&self) -> Result<Ipv4Net, Box<dyn Error + Send + Sync>> { Ok(self.cluster.server().host().ok_or("the kubeconfig names no host")?.parse::<Ipv4Addr>()?.into()) }

    pub fn program(&self, script: &str) -> Program { program(&self.image, script) }
    pub fn tools(&self) -> Program { Program { image: self.tools.clone(), .. } }
    pub fn web(&self, page: &str) -> Program { web(&self.image, page) }

    pub async fn namespace(&self, purpose: &str) -> Result<Namespace, KubernetesError> {
        let namespace = self.cluster.namespace(unique(purpose), project("shop"));
        namespace.create(deadline()).await?;
        Ok(namespace)
    }

    pub fn login(&self, user: &str) -> Result<Cluster, KubernetesError> {
        let mut login = self.login.clone();
        login.auth_info.impersonate = Some(user.to_owned());
        Cluster::connect(login)
    }

    pub async fn join(&self, purpose: &str) -> Result<OwnNode, Box<dyn Error + Send + Sync>> {
        let (name, network) = (unique(purpose), Network::open(&self.network)?);
        let options = [format!("--volume={}:/srv/cluster:ro", self.network)];
        let [system] = SystemContainer::launch(&network, [Launch { hostname: &name, authorized_key: "none", options: &options, volume: Some(zirbana_docker_tests::Volume::K3s) }])?;
        system.exec(&["sh", "/srv/cluster/install", "agent", "/srv/cluster/images.tar"], "")?;
        let node = OwnNode { system, cluster: self.cluster.clone() };
        node.wait_ready().await?;
        Ok(node)
    }
}

#[derive(Debug, Clone)]
pub struct OwnNode {
    pub system: SystemContainer,
    cluster: Cluster,
}

impl OwnNode {
    pub fn hostname(&self) -> &str { &self.system.hostname }

    pub async fn wait_ready(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        eventually(async || {
            let node = self.cluster.node(self.hostname()).await?;
            Ok(node.as_ref().is_some_and(|node| node.readiness == Readiness::Ready).ok_or_else(|| format!("the node does not serve: {node:?}"))?)
        })
        .await
    }

    pub fn sh(&self, script: &str) -> io::Result<String> { self.system.exec(&["sh", "-ec", &format!("cd {FOLDER}; {script}")], "") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS]

pub fn project(name: &str) -> Owner { Owner::new("zirbana-tests", name) }
pub fn unique(purpose: &str) -> String { format!("{purpose}-{:08x}", Uuid::new_v4().as_fields().0) }

pub fn behind(namespace: &Namespace, point: &Arc<Failpoint>) -> Namespace {
    let point = Arc::clone(point);
    let cluster = namespace.cluster.clone().fenced(move || {
        let point = Arc::clone(&point);
        async move { point.call(ready(Ok(())), || "the connection is cut".into()).await }.boxed()
    });
    cluster.namespace(&namespace.name, namespace.owner.clone())
}

// --- [PROGRAMS]

pub fn program(image: &PinnedImage, script: &str) -> Program {
    let stop = Stop { signal: None, within: Duration::from_secs(2) };
    Program { image: image.clone(), command: Some(nev!["sh".to_owned(), "-ec".to_owned(), script.to_owned()]), stop, .. }
}

pub fn web(image: &PinnedImage, page: &str) -> Program {
    let script = format!("mkdir /www; echo {page} >/www/index.html; trap 'exit 0' TERM; httpd -f -p {PORT} -h /www & wait");
    Program { listener: Some(Listener { port: PORT, drain: Duration::from_secs(1), .. }), ..program(image, &script) }
}

pub async fn start(version: &Version, workload: Workload, copies: u16) -> Result<(), KubernetesError> {
    version.apply(workload, copies).await?;
    version.wait_ready(deadline()).await
}

pub async fn get_page(mut connection: impl AsyncRead + AsyncWrite + Unpin) -> io::Result<String> {
    let mut answer = String::new();
    connection.write_all(b"GET / HTTP/1.0\r\n\r\n").await?;
    connection.read_to_string(&mut answer).await?;
    answer.trim_end().rsplit_once('\n').map(|(_, page)| page.to_owned()).ok_or_else(|| io::Error::other(format!("no page in {answer:?}")))
}

// --- [PODS]

pub fn on_node(node: &str, workload: Workload) -> Workload {
    const NAME: &str = "host";
    let mounted = |container: Container| {
        let mount = VolumeMount { mount_path: format!("/{NAME}"), name: NAME.to_owned(), ..VolumeMount::default() };
        Container { volume_mounts: Some(container.volume_mounts.into_iter().flatten().chain([mount]).collect()), ..container }
    };
    let folder = HostPathVolumeSource { path: FOLDER.to_owned(), type_: Some("DirectoryOrCreate".to_owned()) };
    let folder = Volume { host_path: Some(folder), name: NAME.to_owned(), ..Volume::default() };
    let spec = workload.template.spec.map(|spec| PodSpec {
        containers: spec.containers.into_iter().map(mounted).collect(),
        node_selector: Some([("kubernetes.io/hostname".to_owned(), node.to_owned())].into()),
        tolerations: Some(vec![Toleration { key: Some("zirbana-tests".to_owned()), operator: Some("Exists".to_owned()), ..Toleration::default() }]),
        volumes: Some(spec.volumes.into_iter().flatten().chain([folder]).collect()),
        ..spec
    });
    Workload { template: PodTemplateSpec { spec, ..workload.template }, ..workload }
}

pub fn pod(name: &str, program: &Program) -> Pod {
    let PodTemplateSpec { metadata, spec } = program.workload(name, &BTreeMap::from([("app".to_owned(), name.to_owned())])).template;
    Pod { metadata: ObjectMeta { name: Some(name.to_owned()), ..metadata.unwrap_or_default() }, spec, status: None }
}

pub async fn run_pod(namespace: &Namespace, pod: &Pod) -> Result<Pod, Box<dyn Error + Send + Sync>> {
    namespace.objects().create(&PostParams::default(), pod).await?;
    wait_ready(namespace, &pod.name_any()).await
}

pub async fn wait_ready(namespace: &Namespace, pod: &str) -> Result<Pod, Box<dyn Error + Send + Sync>> {
    let is_ready = |pod: Option<&Pod>| {
        let mut conditions = pod.and_then(|pod| pod.status.as_ref()).into_iter().flat_map(|status| status.conditions.iter().flatten());
        conditions.any(|condition| condition.type_ == "Ready" && condition.status == "True")
    };
    wait_for(namespace.objects(), pod, is_ready).await?.ok_or_else(|| format!("pod `{pod}` is gone").into())
}

// --- [WAITS]

pub fn deadline() -> Instant { Instant::now() + Duration::from_mins(1) }

pub async fn eventually<T>(observe: impl AsyncFn() -> Result<T, Box<dyn Error + Send + Sync>>) -> Result<T, Box<dyn Error + Send + Sync>> {
    let until = deadline();
    loop {
        match observe().await {
            Err(_) if Instant::now() < until => sleep(Duration::from_millis(100)).await,
            observed => break observed,
        }
    }
}

pub async fn wait_for<K: Object + Send + 'static>(objects: Api<K>, name: &str, condition: impl Condition<K>) -> Result<Option<K>, Box<dyn Error + Send + Sync>> {
    Ok(timeout_at(deadline(), await_condition(objects, name, condition)).await??)
}
