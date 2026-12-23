use std::path::Path;

use crate::DeploymentError;
use crate::definition::DefinitionError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    TypeScript,
    Python,
}

pub(crate) struct Runtime {
    pub(crate) file: &'static str,
    pub(crate) program: &'static str,
    pub(crate) arguments: &'static [&'static str],
    pub(crate) unset: &'static [&'static str],
}

impl Language {
    pub(crate) const fn runtime(self) -> Runtime {
        match self {
            Self::TypeScript => Runtime {
                file: "backend.ts",
                program: "node",
                arguments: &["--input-type=module", "--eval", r#"await import(process.env.ZIRBANA_EVALUATOR ?? "zirbana/evaluation")"#],
                unset: &["NODE_OPTIONS"],
            },
            Self::Python => Runtime { file: "backend.py", program: "python3", arguments: &["-m", "zirbana.evaluation"], unset: &["PYTHONSAFEPATH", "PYTHONINSPECT"] },
        }
    }

    #[must_use]
    pub const fn file(self) -> &'static str { self.runtime().file }

    #[must_use]
    pub const fn program(self) -> &'static str { self.runtime().program }

    pub(crate) async fn detect(folder: &Path) -> Result<Self, DeploymentError> {
        let present = async |language: Self| fs_err::tokio::try_exists(folder.join(language.file())).await.map_err(|source| DeploymentError::from(DefinitionError::Read(source)));
        match tokio::join!(present(Self::TypeScript), present(Self::Python)) {
            (Ok(true), Ok(false)) => Ok(Self::TypeScript),
            (Ok(false), Ok(true)) => Ok(Self::Python),
            (Ok(false), Ok(false)) => Err(DefinitionError::Missing.into()),
            (Ok(true), Ok(true)) => Err(DefinitionError::Ambiguous.into()),
            (Err(first), Err(second)) => Err(DeploymentError::Observations(nonempty_collections::nev![first, second])),
            (Err(error), Ok(_)) | (Ok(_), Err(error)) => Err(error),
        }
    }
}
