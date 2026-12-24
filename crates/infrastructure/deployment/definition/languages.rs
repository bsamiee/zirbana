use std::path::Path;

use validated::Validated;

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
        let (typescript, python) = tokio::join!(present(Self::TypeScript), present(Self::Python));
        match Validated::from(typescript).map2(Validated::from(python), |typescript, python| (typescript, python)).ok().map_err(DeploymentError::observations)? {
            (true, false) => Ok(Self::TypeScript),
            (false, true) => Ok(Self::Python),
            (false, false) => Err(DefinitionError::Missing.into()),
            (true, true) => Err(DefinitionError::Ambiguous.into()),
        }
    }
}
