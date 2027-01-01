use core::fmt::Debug;
use core::future::ready;
use core::iter;
use core::ops::ControlFlow;
use core::pin::{Pin, pin};
use core::time::Duration;
use std::io::ErrorKind;

use futures::future::{join, join_all};
use futures::{Stream, StreamExt, stream};
use itertools::{Itertools, chain};
use k8s_openapi::api::authorization::v1::{ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec};
use k8s_openapi::api::core::v1::Event;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams, Preconditions};
use kube::core::{Status, response::StatusDetails};
use kube::runtime::WatchStreamExt;
use kube::runtime::watcher::watch_object;
use kube::{Api, Resource, ResourceExt};
use serde::{Serialize, de::DeserializeOwned};
use tokio::time::{Instant, sleep, timeout_at};

use crate::client::{Namespace, Scope};
use crate::errors::{KubernetesError, ObjectName};
use crate::pods::Obstacle;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LIFECYCLE: [&str; 3] = ["delete", "list", "watch"];

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Object: Resource<Scope: Scope, DynamicType = ()> + Clone + Debug + DeserializeOwned + Serialize + Send + Sync + 'static {}

impl<K: Resource<Scope: Scope, DynamicType = ()> + Clone + Debug + DeserializeOwned + Serialize + Send + Sync + 'static> Object for K {}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBJECTS]

impl ObjectName {
    pub(crate) fn of<K: Object>(name: impl Into<String>) -> Self { Self { kind: K::kind(&()).into_owned(), name: name.into() } }
}

impl Namespace {
    pub(crate) async fn owned<K: Object>(&self, name: &str) -> Result<Option<K>, KubernetesError> {
        let object = self.objects::<K>().get_opt(name).await?;
        object.map(|object| self.owner.owns(object.meta().labels.as_ref()).then_some(object).ok_or_else(|| KubernetesError::Foreign { object: ObjectName::of::<K>(name) })).transpose()
    }

    pub(crate) async fn list<K: Object>(&self, labels: Option<&str>) -> Result<Vec<K>, KubernetesError> {
        let labels = iter::once(&*self.owner.to_string()).chain(labels).join(",");
        Ok(self.objects::<K>().list(&ListParams::default().labels(&labels)).await?.items)
    }

    pub(crate) async fn visible<K: Object>(&self, selection: &ListParams) -> Result<Vec<K>, KubernetesError> {
        match self.objects::<K>().list(selection).await.map_err(KubernetesError::from) {
            Err(failure) if matches!(failure.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied) => Ok(Vec::new()),
            objects => Ok(objects?.items),
        }
    }

    pub(crate) async fn events(&self, fields: &str) -> Result<Vec<Event>, KubernetesError> { self.visible(&ListParams::default().fields(fields)).await }

    pub(crate) async fn apply<K: Object>(&self, object: K) -> Result<K, KubernetesError> { self.revise(object, PatchParams::default()).await }

    pub(crate) async fn supply<K: Object>(&self, owner: &OwnerReference, dependents: impl IntoIterator<Item = K>) -> Result<(), KubernetesError> {
        each(dependents, async |mut dependent| {
            *dependent.owner_references_mut() = vec![owner.clone()];
            self.apply(dependent).await.map(drop)
        })
        .await
    }

    pub(crate) async fn remove<K: Object>(&self, name: &str) -> Result<(), KubernetesError> {
        let Some(current) = self.owned::<K>(name).await? else { return Ok(()) };
        delete(&self.objects::<K>(), name, &current.uid().unwrap_or_default()).await
    }

    async fn revise<K: Object>(&self, object: K, params: PatchParams) -> Result<K, KubernetesError> {
        let current = self.owned::<K>(&object.name_any()).await?;
        self.send(succeeding(object, current), params).await
    }

    pub(crate) async fn send<K: Object>(&self, mut object: K, params: PatchParams) -> Result<K, KubernetesError> {
        object.labels_mut().extend(self.owner.labels());
        let params = PatchParams { field_manager: Some(self.owner.field_manager()), ..params }.force().validation_strict();
        Ok(self.objects::<K>().patch(&object.name_any(), &params, &Patch::Apply(&object)).await?)
    }
}

pub(crate) async fn each<Item, Work: Future<Output = Result<(), KubernetesError>>>(items: impl IntoIterator<Item = Item>, work: impl FnMut(Item) -> Work) -> Result<(), KubernetesError> {
    join_all(items.into_iter().map(work)).await.into_iter().collect()
}

pub(crate) async fn delete<K: Object>(objects: &Api<K>, name: &str, uid: &str) -> Result<(), KubernetesError> {
    let params = DeleteParams::background().preconditions(Preconditions { uid: Some(uid.to_owned()), resource_version: None });
    match objects.delete_opt(name, &params).await {
        Err(kube::Error::Api(refusal)) if refusal.is_conflict() => Ok(()),
        deleted => Ok(deleted.map(drop)?),
    }
}

pub(crate) fn succeeding<K: Object>(mut object: K, current: Option<K>) -> K {
    const ABSENT: &str = "1";
    object.meta_mut().resource_version = current.is_none().then(|| ABSENT.to_owned());
    object.meta_mut().uid = current.and_then(|current| current.uid());
    object
}

// --- [REHEARSALS]

impl Namespace {
    pub(crate) async fn rehearse<K: Object>(&self, object: K, verbs: &[&str]) -> Vec<KubernetesError> {
        let name = object.name_any();
        let refused = self.revise(object, PatchParams::default().dry_run()).await.err();
        let writing = refused.as_ref().map_or_default(|_| &["create", "get", "patch"][..]);
        let (unwritable, denied) = join(self.denied::<K>(Some(&name), writing), self.denied::<K>(Some(&name), verbs)).await;
        let refused = refused.filter(|failure| unwritable.is_empty() || failure.kind() != ErrorKind::PermissionDenied);
        chain!(unwritable, denied, refused).collect()
    }

    pub(crate) async fn denied<K: Object>(&self, name: Option<&str>, verbs: &[&str]) -> Vec<KubernetesError> {
        join_all(verbs.iter().map(|verb| self.permitted::<K>(name, verb))).await.into_iter().filter_map(Result::err).collect()
    }

    async fn permitted<K: Object>(&self, name: Option<&str>, verb: &str) -> Result<(), KubernetesError> {
        let (group, resource) = (K::group(&()).into_owned(), K::plural(&()).into_owned());
        let refusal = format!("this login has no right to {verb} {resource} in namespace `{}`", self.name);
        let details = StatusDetails { name: name.unwrap_or_default().to_owned(), group: group.clone(), kind: resource.clone(), uid: String::new(), causes: Vec::new(), retry_after_seconds: 0 };
        let right = ResourceAttributes {
            group: Some(group),
            name: name.map(str::to_owned),
            namespace: Some(self.name.clone()),
            resource: Some(resource),
            verb: Some(verb.to_owned()),
            ..ResourceAttributes::default()
        };
        let spec = SelfSubjectAccessReviewSpec { non_resource_attributes: None, resource_attributes: Some(right) };
        let review = self.objects().create(&PostParams::default(), &SelfSubjectAccessReview { spec, ..SelfSubjectAccessReview::default() }).await?;
        review.status.is_some_and(|status| status.allowed).ok_or_else(|| KubernetesError::Status(Status::failure(&refusal, "Forbidden").with_code(403).with_details(details).boxed()))
    }
}

// --- [WAITS]

impl Namespace {
    pub(crate) async fn vacated<K: Object, W: Into<Obstacle>>(&self, name: &str, deadline: Instant, remainder: impl Fn(&K) -> W) -> Result<(), KubernetesError> {
        self.settle(name, deadline, |current: Option<K>| {
            let leaving = current.filter(|current| current.meta().deletion_timestamp.is_some());
            leaving.map_or(ControlFlow::Break(Ok(())), |leaving| ControlFlow::Continue(remainder(&leaving)))
        })
        .await
    }

    pub(crate) async fn settle<K: Object, T, W: Into<Obstacle>>(
        &self,
        name: &str,
        deadline: impl Into<Option<Instant>>,
        observe: impl Fn(Option<K>) -> ControlFlow<Result<T, KubernetesError>, W>,
    ) -> Result<T, KubernetesError> {
        until(ObjectName::of::<K>(name), deadline, watch_object(self.objects::<K>(), name).default_backoff(), observe).await
    }
}

pub(crate) fn observing<K: Object, State: Future>(objects: Api<K>, name: &str, mut observe: impl FnMut() -> State) -> Pin<Box<impl Stream<Item = State::Output>>> {
    const RESYNC: Duration = Duration::from_secs(5);
    const BATCH: usize = 64;
    let turns = stream::once(ready(())).chain(stream::repeat(()).then(|()| sleep(RESYNC)));
    let changes = watch_object(objects, name).default_backoff().map(drop);
    Box::pin(stream::select(changes, turns).ready_chunks(BATCH).then(move |_| observe()))
}

pub(crate) fn until<S, E: Into<KubernetesError>, T, W: Into<Obstacle>>(
    object: ObjectName,
    deadline: impl Into<Option<Instant>>,
    states: impl Stream<Item = Result<S, E>>,
    observe: impl Fn(S) -> ControlFlow<Result<T, KubernetesError>, W>,
) -> Pin<Box<impl Future<Output = Result<T, KubernetesError>>>> {
    let deadline = deadline.into();
    Box::pin(async move {
        let mut states = pin!(states);
        let mut obstacle = Obstacle::Waiting("the cluster has not shown it yet".to_owned());
        loop {
            let state = match deadline {
                Some(end) => timeout_at(end, states.next()).await.ok().flatten(),
                None => states.next().await,
            };
            obstacle = match state.map(|state| state.map_err(Into::<KubernetesError>::into).map(&observe)) {
                Some(Ok(ControlFlow::Break(outcome))) => break outcome,
                Some(Ok(ControlFlow::Continue(next))) => next.into(),
                Some(Err(failure)) if failure.is_transient() => failure.to_string().into(),
                Some(Err(failure)) => break Err(failure),
                None => break Err(KubernetesError::Pending { object, obstacle }),
            };
        }
    })
}
