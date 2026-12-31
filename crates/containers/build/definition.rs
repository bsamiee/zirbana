use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt, stream};
use gix::ObjectId;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use zirbana_registry::{Host, PinnedImage};

use crate::dockerfile::identity;
use crate::ecosystems::recipe::{DEPENDENCIES, Inputs, Purpose, Recipe, SOURCES, file_server};
use crate::ecosystems::{Application, EcosystemError, Evaluation, join_within};
use crate::image::{BuildContext, Content, Dockerfile, Image};
use crate::source::{Reading, Snapshot, SourceError, WorkingTree};
use crate::variables::{Variable, VariableName};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const BUILD_CONTEXT: &str = "context";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display, derive_more::FromStr, DeserializeFromStr, SerializeDisplay)]
pub(crate) struct Tree(pub(crate) ObjectId);

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Capture<Files = Snapshot> {
    pub(crate) definition: Definition,
    pub(crate) context: Files,
    pub(crate) contexts: BTreeMap<String, Files>,
}

impl<Files: Serialize> Capture<Files> {
    pub fn digest(&self) -> Digest { identity(self) }
}

impl Capture {
    const KEY: &str = "x.image-definition.capture";

    pub(crate) fn generated(image: &Image, dockerfile: String, native: bool, variables: BTreeMap<VariableName, Variable>, context: Snapshot) -> Self {
        let definition = Definition { dockerfile, origin: Origin::Generated { native }, target: None, contexts: BTreeMap::new(), variables, labels: image.labels.clone() };
        Self { definition, context, contexts: BTreeMap::new() }
    }

    pub(crate) fn recorded(annotations: &BTreeMap<String, String>) -> Option<Digest> { annotations.get(Self::KEY)?.parse().ok() }

    pub(crate) fn record(&self) -> (String, String) { (Self::KEY.to_owned(), self.digest().to_string()) }

    pub const fn context(&self) -> &Snapshot { &self.context }

    pub(crate) fn folders(&self) -> Vec<(String, &Snapshot)> {
        iter::chain([(BUILD_CONTEXT.to_owned(), &self.context)], self.contexts.iter().map(|(name, files)| (nested(BUILD_CONTEXT, name), files))).collect()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Definition {
    pub(crate) dockerfile: String,
    pub(crate) origin: Origin,
    pub(crate) target: Option<String>,
    pub(crate) contexts: BTreeMap<String, Context>,
    pub(crate) variables: BTreeMap<VariableName, Variable>,
    pub(crate) labels: BTreeMap<String, String>,
}

impl Definition {
    pub(crate) const fn is_generated(&self) -> bool { matches!(self.origin, Origin::Generated { .. }) }

    pub(crate) fn apps(&self) -> Vec<&Self> {
        let used = self.contexts.values().filter_map(|context| match context {
            Context::App(app) => Some(app.apps()),
            Context::Folder | Context::Image(_) => None,
        });
        iter::chain([self], used.flatten()).collect()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Origin {
    Declared { filename: String, context: PathBuf },
    Generated { native: bool },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Context {
    App(Box<Definition>),
    Folder,
    Image(PinnedImage),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WORKING_TREE]

impl WorkingTree {
    pub async fn capture<E>(&self, image: &Image, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Capture, E>
    where E: From<EcosystemError> + From<SourceError> {
        self.define(image, &run).await
    }

    pub(crate) async fn define<E>(&self, image: &Image, run: &impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Capture, E>
    where E: From<EcosystemError> + From<SourceError> {
        let generated = generated_files(&image.generated)?;
        let (dockerfile, native, variables, context) = match &image.content {
            Content::Application(application) => {
                let recipe = self.recipe(application, Purpose::Release, run).await?;
                let [dependencies, sources] = self.inputs(&recipe, generated).await?;
                (recipe.release(), recipe.native, application.variables.clone(), self.compose(vec![(DEPENDENCIES, dependencies), (SOURCES, sources)]).await?)
            }
            Content::Files(folder) => {
                let folder = join_within("", folder)?;
                let served = self.scope(BTreeSet::from([PathBuf::from(&folder)])).await?.with_files(generated).await?;
                (file_server(&folder), true, BTreeMap::new(), served)
            }
            Content::Dockerfile(dockerfile) => return self.declared(image, dockerfile, generated, run).await,
        };
        Ok(Capture::generated(image, dockerfile, native, variables, context))
    }

    async fn declared<E>(&self, image: &Image, dockerfile: &Dockerfile, generated: BTreeMap<String, Vec<u8>>, run: &impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Capture, E>
    where E: From<EcosystemError> + From<SourceError> {
        let (path, folder) = (join_within("", &dockerfile.path)?, dockerfile.folder()?);
        generated.keys().try_for_each(|name| Path::new(name).starts_with(&folder).ok_or_else(|| EcosystemError::OutsideContext { path: name.into(), context: folder.clone() }))?;
        let reading = stream::iter(&dockerfile.contexts).then(async |(name, context)| {
            let name = familiar_name(name)?;
            let (context, folders) = match context {
                BuildContext::App(app) => {
                    let Capture { definition, context, contexts } = Box::pin(self.define(app, run)).await?;
                    let deeper = contexts.into_iter().map(|(deeper, files)| (nested(&name, &deeper), files));
                    (Context::App(Box::new(definition)), iter::chain([(name.clone(), context)], deeper).collect())
                }
                BuildContext::Folder(folder) => {
                    let folder = PathBuf::from(join_within("", folder)?);
                    (Context::Folder, vec![(name.clone(), self.context(&self.source, folder.clone(), vec![folder.join(".dockerignore")]).await?)])
                }
                BuildContext::Image(image) => (Context::Image(image.clone()), Vec::new()),
            };
            Ok::<_, E>(((name, context), folders))
        });
        let (contexts, folders): (BTreeMap<_, _>, Vec<_>) = reading.try_collect::<Vec<_>>().await?.into_iter().unzip();

        let source = self.source.with_files(generated).await?;
        let text = self.text(&source, PathBuf::from(&path)).await?;
        let ignore_files = vec![Path::new(&path).with_added_extension("dockerignore"), folder.join(".dockerignore")];
        let context = self.context(&source, folder.clone(), ignore_files).await?;
        let origin = Origin::Declared { filename: path.rsplit('/').next().unwrap_or(&path).to_owned(), context: folder };
        let definition = Definition { dockerfile: text, origin, target: dockerfile.target.clone(), contexts, variables: dockerfile.variables.clone(), labels: image.labels.clone() };
        Ok(Capture { definition, context, contexts: folders.into_iter().flatten().collect() })
    }

    pub(crate) async fn recipe<E>(&self, application: &Application, purpose: Purpose, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Arc<Recipe>, E>
    where E: From<EcosystemError> + From<SourceError> {
        let manifests = self.manifests().await?;
        let is_known = |known: &&Reading| (&known.application, known.purpose, &known.manifests) == (application, purpose, manifests);
        let known = self.readings.lock().iter().find(is_known).map(|known| Arc::clone(&known.recipe));
        if let Some(recipe) = known {
            return Ok(recipe);
        }
        let recipe = Arc::new(application.recipe(purpose, manifests, run).await?);
        let mut readings = self.readings.lock();
        readings.retain(|known| known.manifests == *manifests);
        readings.push(Reading { application: application.clone(), purpose, manifests: Arc::clone(manifests), recipe: Arc::clone(&recipe) });
        Ok(recipe)
    }

    pub(crate) async fn select(&self, inputs: &Inputs) -> Result<Snapshot, SourceError> { self.scope(inputs.select(self.paths())).await?.with_files(inputs.texts.clone()).await }

    pub(crate) async fn inputs(&self, recipe: &Recipe, generated: BTreeMap<String, Vec<u8>>) -> Result<[Snapshot; 2], SourceError> {
        let dependencies = self.select(&recipe.dependencies.inputs).await?;
        Ok([dependencies, self.select(&recipe.build.inputs).await?.with_files(generated).await?])
    }
}

pub(crate) fn generated_files(generated: &BTreeMap<String, String>) -> Result<BTreeMap<String, Vec<u8>>, EcosystemError> {
    generated.iter().map(|(path, text)| Ok((join_within("", path)?, text.as_bytes().to_vec()))).collect()
}

// --- [NAMES]

pub(crate) fn nested(parent: &str, name: &str) -> String { format!("{parent}#{name}") }

pub(crate) fn familiar_name(context: &str) -> Result<String, EcosystemError> {
    let reference = context.parse::<Reference>().map_err(EcosystemError::malformed(format!("the name of the build context `{context}`")))?;
    let (registry, repository) = (Host::from(&reference), reference.repository());
    let name = match repository.strip_prefix("library/") {
        Some(official) if registry == Host::DOCKER_HUB => official.to_owned(),
        _ if registry == Host::DOCKER_HUB => repository.to_owned(),
        _ => format!("{registry}/{repository}"),
    };
    Ok(match reference.tag() {
        None | Some("latest") => name,
        Some(tag) => format!("{name}:{tag}"),
    })
}
