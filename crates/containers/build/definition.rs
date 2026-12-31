use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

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
use crate::image::{BuildContext, Content, Dockerfile};
use crate::source::{Snapshot, SourceError, WorkingTree};
use crate::variables::{VariableError, VariableName};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display, derive_more::FromStr, DeserializeFromStr, SerializeDisplay)]
pub(crate) struct Tree(pub(crate) ObjectId);

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageDefinition<Files = Snapshot> {
    pub(crate) build: BuildDefinition<Files>,
    pub(crate) labels: BTreeMap<String, String>,
}

impl<Files> ImageDefinition<Files> {
    pub(crate) fn try_map<Other, E>(&self, mut map: impl FnMut(&Files) -> Result<Other, E>) -> Result<ImageDefinition<Other>, E> {
        Ok(ImageDefinition { build: self.build.try_map(&mut map)?, labels: self.labels.clone() })
    }

    pub(crate) fn map<Other>(&self, map: impl Fn(&Files) -> Other) -> ImageDefinition<Other> {
        let Ok(mapped) = self.try_map(|files| Ok::<_, !>(map(files)));
        mapped
    }
}

impl ImageDefinition {
    const KEY: &str = "x.image-definition.capture";

    pub(crate) fn recorded(annotations: &BTreeMap<String, String>) -> Option<Digest> { annotations.get(Self::KEY)?.parse().ok() }

    pub(crate) fn record(&self) -> (String, String) { (Self::KEY.to_owned(), self.digest().to_string()) }

    pub(crate) fn stored(&self) -> ImageDefinition<Tree> { self.map(|files| Tree(files.tree())) }

    pub(crate) fn digest(&self) -> Digest { self.stored().digest() }
}

impl ImageDefinition<Tree> {
    pub(crate) fn digest(&self) -> Digest { identity(self) }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildDefinition<Files = Snapshot> {
    pub(crate) files: Files,
    pub(crate) dockerfile: String,
    pub(crate) origin: DockerfileOrigin<Files>,
    pub(crate) variables: Variables,
}

impl<Files> BuildDefinition<Files> {
    pub(crate) const fn declared(&self) -> Option<&DeclaredDockerfile<Files>> {
        match &self.origin {
            DockerfileOrigin::Declared(declared) => Some(declared),
            DockerfileOrigin::Generated { .. } => None,
        }
    }

    pub(crate) const fn cross_compiles(&self) -> bool {
        match self.origin {
            DockerfileOrigin::Generated { native } => native,
            DockerfileOrigin::Declared(_) => false,
        }
    }

    // --- [CONTEXTS]

    pub(crate) fn contexts(&self) -> impl Iterator<Item = (&str, &ContextDefinition<Files>)> {
        self.declared().into_iter().flat_map(|declared| &declared.contexts).map(|(name, context)| (name.as_str(), context))
    }

    pub(crate) fn with_apps(&self) -> Vec<&Self> {
        let apps = self.contexts().filter_map(|(_, context)| match context {
            ContextDefinition::App(app) => Some(app.with_apps()),
            ContextDefinition::Folder(_) | ContextDefinition::Image(_) => None,
        });
        iter::chain([self], apps.flatten()).collect()
    }

    pub(crate) fn folders(&self, name: &str) -> Vec<(String, &Files)> {
        let contexts = self.contexts().flat_map(|(context, definition)| {
            let name = context_name(name, context);
            match definition {
                ContextDefinition::App(app) => app.folders(&name),
                ContextDefinition::Folder(files) => vec![(name, files)],
                ContextDefinition::Image(_) => Vec::new(),
            }
        });
        iter::chain([(name.to_owned(), &self.files)], contexts).collect()
    }

    fn try_map<Other, E>(&self, map: &mut impl FnMut(&Files) -> Result<Other, E>) -> Result<BuildDefinition<Other>, E> {
        let files = map(&self.files)?;
        let origin = match &self.origin {
            DockerfileOrigin::Generated { native } => DockerfileOrigin::Generated { native: *native },
            DockerfileOrigin::Declared(DeclaredDockerfile { filename, context, contexts, target }) => {
                let contexts = contexts.iter().map(|(name, context)| {
                    let context = match context {
                        ContextDefinition::App(app) => ContextDefinition::App(Box::new(app.try_map(map)?)),
                        ContextDefinition::Folder(files) => ContextDefinition::Folder(map(files)?),
                        ContextDefinition::Image(image) => ContextDefinition::Image(image.clone()),
                    };
                    Ok((name.clone(), context))
                });
                DockerfileOrigin::Declared(DeclaredDockerfile { filename: filename.clone(), context: context.clone(), contexts: contexts.collect::<Result<_, E>>()?, target: target.clone() })
            }
        };
        Ok(BuildDefinition { files, dockerfile: self.dockerfile.clone(), origin, variables: self.variables.clone() })
    }
}

impl BuildDefinition {
    pub(crate) const fn generated(dockerfile: String, native: bool, variables: Variables, files: Snapshot) -> Self {
        Self { files, dockerfile, origin: DockerfileOrigin::Generated { native }, variables }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Variables {
    pub(crate) arguments: BTreeMap<VariableName, String>,
    pub(crate) secrets: BTreeSet<VariableName>,
}

impl Variables {
    pub(crate) fn of(content: &Content) -> Result<Self, VariableError> {
        match content {
            Content::Application(Application { arguments, secrets, .. })
            | Content::Files { from: Some(Application { arguments, secrets, .. }), .. }
            | Content::Dockerfile(Dockerfile { arguments, secrets, .. }) => match secrets.iter().find(|name| arguments.contains_key(*name)) {
                Some(name) => Err(VariableError::Public { name: name.clone() }),
                None => Ok(Self { arguments: arguments.clone(), secrets: secrets.clone() }),
            },
            Content::Files { from: None, .. } => Ok(Self::default()),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum DockerfileOrigin<Files = Snapshot> {
    Declared(DeclaredDockerfile<Files>),
    Generated { native: bool },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeclaredDockerfile<Files = Snapshot> {
    pub(crate) filename: String,
    pub(crate) context: PathBuf,
    #[serde(default = "BTreeMap::new", skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) contexts: BTreeMap<String, ContextDefinition<Files>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ContextDefinition<Files = Snapshot> {
    App(Box<BuildDefinition<Files>>),
    Folder(Files),
    Image(PinnedImage),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WORKING_TREE]

impl WorkingTree {
    pub(crate) async fn define<E>(&self, content: &Content, generated: &BTreeMap<String, String>, run: &impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildDefinition, E>
    where E: From<EcosystemError> + From<SourceError> {
        let (variables, generated) = (Variables::of(content).map_err(EcosystemError::from)?, generated_files(generated)?);
        let (application, folder) = match content {
            Content::Application(application) => (application, None),
            Content::Files { folder, from: Some(application) } => (application, Some(folder.as_path())),
            Content::Files { folder, from: None } => {
                let folder = join_within("", folder)?;
                let files = self.scope(BTreeSet::from([PathBuf::from(&folder)])).await?.with_files(generated).await?;
                return Ok(BuildDefinition::generated(file_server(Some(&folder)), true, variables, files));
            }
            Content::Dockerfile(dockerfile) => return self.declared(dockerfile, variables, generated, run).await,
        };
        let recipe = application.recipe(Purpose::Release, self.manifests().await?, run).await?.serving(application, folder)?;
        let [dependencies, sources] = self.contexts(&recipe, generated).await?;
        let files = self.compose(vec![(DEPENDENCIES, dependencies), (SOURCES, sources)]).await?;
        Ok(BuildDefinition::generated(recipe.release(), recipe.native, variables, files))
    }

    async fn declared<E>(
        &self,
        Dockerfile { path, context, contexts, target, .. }: &Dockerfile,
        variables: Variables,
        generated: BTreeMap<String, Vec<u8>>,
        run: &impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
    ) -> Result<BuildDefinition, E>
    where
        E: From<EcosystemError> + From<SourceError>,
    {
        let path = join_within("", path)?;
        let (parent, filename) = path.rsplit_once('/').unwrap_or(("", &path));
        let context = PathBuf::from(context.as_ref().map(|folder| join_within("", folder)).transpose()?.unwrap_or_else(|| parent.to_owned()));
        generated.keys().try_for_each(|name| Path::new(name).starts_with(&context).ok_or_else(|| EcosystemError::OutsideContext { path: name.into(), context: context.clone() }))?;
        let contexts = stream::iter(contexts).then(async |(name, context)| Ok::<_, E>((familiar_name(name)?, self.context_definition(context, run).await?)));
        let contexts = contexts.try_collect::<BTreeMap<_, _>>().await?;

        let tree = self.with_files(generated).await?;
        let dockerfile = tree.text(PathBuf::from(&path)).await?;
        let ignore_files = vec![Path::new(&path).with_added_extension("dockerignore"), context.join(".dockerignore")];
        let files = tree.context(context.clone(), ignore_files).await?;
        let origin = DockerfileOrigin::Declared(DeclaredDockerfile { filename: filename.to_owned(), context, contexts, target: target.clone() });
        Ok(BuildDefinition { files, dockerfile, origin, variables })
    }

    async fn context_definition<E>(&self, context: &BuildContext, run: &impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<ContextDefinition, E>
    where E: From<EcosystemError> + From<SourceError> {
        Ok(match context {
            BuildContext::App { content, generated } => ContextDefinition::App(Box::new(Box::pin(self.define(content, generated, run)).await?)),
            BuildContext::Folder(folder) => {
                let folder = PathBuf::from(join_within("", folder)?);
                ContextDefinition::Folder(self.context(folder.clone(), vec![folder.join(".dockerignore")]).await?)
            }
            BuildContext::Image(image) => ContextDefinition::Image(image.clone()),
        })
    }

    pub(crate) async fn select(&self, inputs: &Inputs) -> Result<Snapshot, SourceError> { self.scope(inputs.select(self.paths())).await?.with_files(inputs.texts.clone()).await }

    pub(crate) async fn contexts(&self, recipe: &Recipe, generated: BTreeMap<String, Vec<u8>>) -> Result<[Snapshot; 2], SourceError> {
        let dependencies = self.select(&recipe.dependencies.inputs).await?;
        Ok([dependencies, self.select(&recipe.build.inputs).await?.with_files(generated).await?])
    }
}

pub(crate) fn generated_files(generated: &BTreeMap<String, String>) -> Result<BTreeMap<String, Vec<u8>>, EcosystemError> {
    generated.iter().map(|(path, text)| Ok((join_within("", path)?, text.as_bytes().to_vec()))).collect()
}

// --- [NAMES]

pub(crate) fn context_name(parent: &str, name: &str) -> String { format!("{parent}/{name}") }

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
