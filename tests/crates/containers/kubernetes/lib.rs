#![feature(default_field_values)]

use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::{env, io};

use futures::FutureExt;
use ipnet::Ipv4Net;
use k8s_openapi::api::authorization::v1::{ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec};
use k8s_openapi::api::core::v1::{Container, HostPathVolumeSource, Node, Pod, PodSpec, PodTemplateSpec, Toleration, Volume, VolumeMount};
use k8s_openapi::api::rbac::v1::{ClusterRole, ClusterRoleBinding, PolicyRule, RoleRef, Subject};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::PostParams;
use kube::config::Kubeconfig;
use kube::runtime::wait::{Condition, await_condition};
use kube::{Api, Resource};
use nonempty_collections::nev;
use secrecy::SecretString;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::OnceCell;
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;
use zirbana_docker_tests::{Launch, Network, SystemContainer};
use zirbana_kubernetes::objects::Object;
use zirbana_kubernetes::program::{Listener, Program, Workload};
use zirbana_kubernetes::{Access, Cluster, KubernetesError, Namespace, Owner};
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::Stop;

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(8080).unwrap();

pub const FOLDER: &str = "/srv/pods";
const KUBECONFIG: &str = "ZIRBANA_TESTS_KUBECONFIG";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SHARED_CLUSTER]

#[derive(Debug, Clone)]
pub struct SharedCluster {
    pub cluster: Cluster,
    image: PinnedImage,
    tools: PinnedImage,
    name: String,
}

impl SharedCluster {
    pub async fn of_this_run() -> Result<Self, Box<dyn Error + Send + Sync>> {
        let access = Access::kubeconfig(&SecretString::from(stated(KUBECONFIG)?), None).await?;
        let [image, tools] = [stated("ZIRBANA_TESTS_KUBERNETES_IMAGE")?.parse()?, stated("ZIRBANA_TESTS_KUBERNETES_TOOLS")?.parse()?];
        Ok(Self { cluster: Cluster::connect(access)?, image, tools, name: format!("zirbana-tests.{}.kubernetes", stated("NEXTEST_RUN_ID")?) })
    }

    pub async fn namespace(&self, purpose: &str) -> Result<Namespace, KubernetesError> {
        let namespace = self.cluster.namespace(unique(purpose), project("shop")?);
        namespace.create(deadline()).await?;
        Ok(namespace)
    }

    pub async fn login(&self, [group, resource]: [&str; 2], verbs: &[&str], others: impl IntoIterator<Item = PolicyRule>) -> Result<Cluster, Box<dyn Error + Send + Sync>> {
        let name = unique("login");
        let metadata = ObjectMeta { name: Some(name.clone()), ..ObjectMeta::default() };
        let rules = others.into_iter().chain([rule([group, resource], verbs)]).collect();
        let api_group = Some(ClusterRole::group(&()).into_owned());
        let role = ClusterRole { aggregation_rule: None, metadata: metadata.clone(), rules: Some(rules) };
        let binding = ClusterRoleBinding {
            metadata,
            role_ref: RoleRef { api_group: api_group.clone(), kind: ClusterRole::kind(&()).into_owned(), name: name.clone() },
            subjects: Some(vec![Subject { api_group, kind: "User".to_owned(), name: name.clone(), namespace: None }]),
        };
        let creation = PostParams::default();
        Api::all(self.cluster.api().clone()).create(&creation, &role).await?;
        Api::all(self.cluster.api().clone()).create(&creation, &binding).await?;

        let mut kubeconfig = Kubeconfig::from_yaml(&stated(KUBECONFIG)?)?;
        kubeconfig.auth_infos.iter_mut().filter_map(|user| user.auth_info.as_mut()).for_each(|user| user.impersonate = Some(name.clone()));
        let cluster = Cluster::connect(Access::kubeconfig(&SecretString::from(serde_json::to_string(&kubeconfig)?), None).await?)?;
        let right = ResourceAttributes { group: Some(group.to_owned()), resource: Some(resource.to_owned()), verb: verbs.first().map(|&verb| verb.to_owned()), ..ResourceAttributes::default() };
        let spec = SelfSubjectAccessReviewSpec { non_resource_attributes: None, resource_attributes: Some(right) };
        let (reviews, review) = (Api::all(cluster.api().clone()), SelfSubjectAccessReview { spec, ..SelfSubjectAccessReview::default() });
        let granting = async {
            while !reviews.create(&creation, &review).await?.status.is_some_and(|status| status.allowed) {
                sleep(Duration::from_millis(100)).await;
            }
            Ok::<_, kube::Error>(())
        };
        timeout_at(deadline(), granting).await??;
        Ok(cluster)
    }

    // --- [PROGRAMS]

    #[must_use]
    pub fn program(&self, script: &str) -> Program { program(&self.image, script) }

    #[must_use]
    pub fn tools(&self) -> Program { Program { image: self.tools.clone(), .. } }

    #[must_use]
    pub fn web(&self, page: &str) -> Program { web(&self.image, page) }

    // --- [NODES]

    pub async fn join(&self, purpose: &str) -> Result<OwnNode, Box<dyn Error + Send + Sync>> {
        let (name, network) = (unique(purpose), Network::open(&self.name)?);
        let options = [format!("--volume={}:/srv/cluster:ro", self.name)];
        let [system] = SystemContainer::launch(&network, [Launch { hostname: &name, authorized_key: "none", options: &options }])?;
        system.exec(&["sh", "/srv/cluster/install", "agent", "/srv/cluster/images.tar"], "")?;
        let node = OwnNode { system, nodes: Api::all(self.cluster.api().clone()) };
        node.wait_readiness("True").await?;
        Ok(node)
    }

    pub fn address(&self) -> Result<Ipv4Net, Box<dyn Error + Send + Sync>> { Ok(self.cluster.server().host().ok_or("the kubeconfig names no host")?.parse::<Ipv4Addr>()?.into()) }
}

// --- [OWN_NODE]

#[derive(Debug, Clone)]
pub struct OwnNode {
    pub system: SystemContainer,
    nodes: Api<Node>,
}

impl OwnNode {
    #[must_use]
    pub fn hostname(&self) -> &str { &self.system.hostname }

    pub async fn wait_readiness(&self, readiness: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        let is_reported = |node: Option<&Node>| {
            let mut conditions = node.and_then(|node| node.status.as_ref()).into_iter().flat_map(|status| status.conditions.iter().flatten());
            conditions.any(|condition| condition.type_ == "Ready" && condition.status == readiness)
        };
        wait_for(self.nodes.clone(), self.hostname(), is_reported).await.map(drop)
    }

    pub fn sh(&self, script: &str) -> io::Result<String> { self.system.exec(&["sh", "-ec", &format!("cd {FOLDER}; {script}")], "") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS]

pub fn project(name: &str) -> Result<Owner, KubernetesError> { Owner::new("zirbana-tests", name) }

#[must_use]
pub fn rule([group, resource]: [&str; 2], verbs: &[&str]) -> PolicyRule {
    let verbs = verbs.iter().map(|&verb| verb.to_owned()).collect();
    PolicyRule { api_groups: Some(vec![group.to_owned()]), resources: Some(vec![resource.to_owned()]), verbs, ..PolicyRule::default() }
}

fn stated(name: &str) -> Result<String, String> { env::var(name).map_err(|_| format!("{name} is not set. Run this case through `cargo nextest run --profile host`, which starts the cluster")) }

#[must_use]
pub fn unique(purpose: &str) -> String { format!("{purpose}-{:08x}", Uuid::new_v4().as_fields().0) }

#[must_use]
pub fn before_first_change<Work>(cluster: &Cluster, work: impl Fn() -> Work + Send + Sync + 'static) -> Cluster
where Work: Future<Output = Result<(), Box<dyn Error + Send + Sync>>> + Send + 'static {
    let interruption = Arc::new((OnceCell::new(), work));
    cluster.clone().fenced(move || {
        let interruption = Arc::clone(&interruption);
        async move {
            let (done, work) = &*interruption;
            done.get_or_try_init(work).await.copied()
        }
        .boxed()
    })
}

#[must_use]
pub fn cut_after(cluster: &Cluster, changes: usize) -> Cluster {
    let made = AtomicUsize::new(0);
    cluster.clone().fenced(move || {
        let is_cut = made.fetch_add(1, Ordering::Relaxed) >= changes;
        async move { if is_cut { Err("the connection is cut".into()) } else { Ok(()) } }.boxed()
    })
}

// --- [PROGRAMS]

#[must_use]
pub fn program(image: &PinnedImage, script: &str) -> Program {
    let stop = Stop { signal: None, within: Duration::from_secs(2) };
    Program { image: image.clone(), command: Some(nev!["sh".to_owned(), "-ec".to_owned(), script.to_owned()]), stop, .. }
}

#[must_use]
pub fn web(image: &PinnedImage, page: &str) -> Program {
    let script = format!("mkdir /www; echo {page} >/www/index.html; trap 'exit 0' TERM; httpd -f -p {PORT} -h /www & wait");
    Program { listener: Some(Listener { port: PORT, drain: Duration::from_secs(1), .. }), ..program(image, &script) }
}

pub async fn get_page(mut connection: impl AsyncRead + AsyncWrite + Unpin) -> io::Result<String> {
    let mut answer = String::new();
    connection.write_all(b"GET / HTTP/1.0\r\n\r\n").await?;
    connection.read_to_string(&mut answer).await?;
    answer.trim_end().rsplit_once('\n').map(|(_, page)| page.to_owned()).ok_or_else(|| io::Error::other(format!("no page in {answer:?}")))
}

// --- [PODS]

#[must_use]
pub fn on_node(node: &str, Workload { template: PodTemplateSpec { metadata, spec }, secrets, listener, ready_within, min_ready }: Workload) -> Workload {
    const NAME: &str = "host";
    let mounted = |container: Container| {
        let mount = VolumeMount { mount_path: format!("/{NAME}"), name: NAME.to_owned(), ..VolumeMount::default() };
        Container { volume_mounts: Some(container.volume_mounts.into_iter().flatten().chain([mount]).collect()), ..container }
    };
    let folder = HostPathVolumeSource { path: FOLDER.to_owned(), type_: Some("DirectoryOrCreate".to_owned()) };
    let folder = Volume { host_path: Some(folder), name: NAME.to_owned(), ..Volume::default() };
    let spec = spec.map(|spec| PodSpec {
        containers: spec.containers.into_iter().map(mounted).collect(),
        node_selector: Some([("kubernetes.io/hostname".to_owned(), node.to_owned())].into()),
        tolerations: Some(vec![Toleration { key: Some("zirbana-tests".to_owned()), operator: Some("Exists".to_owned()), ..Toleration::default() }]),
        volumes: Some(spec.volumes.into_iter().flatten().chain([folder]).collect()),
        ..spec
    });
    Workload { template: PodTemplateSpec { metadata, spec }, secrets, listener, ready_within, min_ready }
}

#[must_use]
pub fn pod(name: &str, program: &Program) -> Pod {
    let PodTemplateSpec { metadata, spec } = program.workload(name, &BTreeMap::from([("app".to_owned(), name.to_owned())])).template;
    Pod { metadata: ObjectMeta { name: Some(name.to_owned()), ..metadata.unwrap_or_default() }, spec, status: None }
}

pub async fn wait_ready(namespace: &Namespace, pod: &str) -> Result<Pod, Box<dyn Error + Send + Sync>> {
    let is_ready = |pod: Option<&Pod>| {
        let mut conditions = pod.and_then(|pod| pod.status.as_ref()).into_iter().flat_map(|status| status.conditions.iter().flatten());
        conditions.any(|condition| condition.type_ == "Ready" && condition.status == "True")
    };
    wait_for(namespace.objects(), pod, is_ready).await?.ok_or_else(|| format!("pod `{pod}` is gone").into())
}

// --- [WAITS]

#[must_use]
pub fn deadline() -> Instant { Instant::now() + Duration::from_mins(1) }

pub async fn wait_for<K: Object + Send + 'static>(objects: Api<K>, name: &str, condition: impl Condition<K>) -> Result<Option<K>, Box<dyn Error + Send + Sync>> {
    Ok(timeout_at(deadline(), await_condition(objects, name, condition)).await??)
}
