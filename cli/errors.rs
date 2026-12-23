use std::io;

use http::StatusCode;
use redis::{ErrorKind, ServerErrorKind};
use sysexits::ExitCode;
use tracing_subscriber::filter::ParseError;
use zirbana_accounts::ProviderError;
use zirbana_backup::RepositoryError;
use zirbana_build::{BuildError, SourceError};
use zirbana_configuration::errors::{ProjectError, ToolFailure};
use zirbana_deployment::accounts::AccountError;
use zirbana_deployment::continuity::BackupError;
use zirbana_deployment::observation::Failure;
use zirbana_deployment::shares::RecordError;
use zirbana_deployment::{DefinitionError, DeliveryError, DeploymentError, DriverError, Exchange, GitHubError, Operation, PackageError, PreviewError, Recovery};
use zirbana_dns::DnsError;
use zirbana_docker::DockerError;
use zirbana_jobs::JobsError;
use zirbana_leases::LeaseError;
use zirbana_lima::LimaError;
use zirbana_machine::MachineError;
use zirbana_machine::docker::PreparationError;
use zirbana_mcp::TransportError;
use zirbana_object_storage::StorageError;
use zirbana_postgres::backup::{InventoryDifference, RestoreError};
use zirbana_postgres::configuration::SettingsError;
use zirbana_postgres::schema::comparison::DriftError;
use zirbana_postgres::{PostgresError, schema};
use zirbana_registry::RegistryError;
use zirbana_reverse_proxy::RouteError;
use zirbana_secret_stores::SecretStoreError;
use zirbana_service_manager::ServiceError;
use zirbana_ssh::SshError;
use zirbana_state::errors::StateFailure;
use zirbana_telemetry::export;
use zirbana_telemetry::storage::StoreError;
use zirbana_terminal::{TerminalError, program};
use zirbana_valkey::ValkeyError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub(crate) enum Action {
    #[display("start a runtime")]
    Runtime,
    #[display("resolve the project directory")]
    Directory,
    #[display("locate the engine executable")]
    Engine,
    #[display("restart under the Docker group")]
    Regroup,
    #[display("listen for telemetry")]
    Listen,
    #[display("serve the telemetry receiver")]
    Serve,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error("could not {action}")]
    Io { action: Action, source: io::Error },
    #[error("a home directory is required through `HOME` or `--home`")]
    MissingHome,
    #[error("`ZIRBANA_LOG` holds no filter of events")]
    Log(#[from] ParseError),
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
}

impl From<TerminalError> for CliError {
    fn from(value: TerminalError) -> Self { Self::Deployment(value.into()) }
}

impl program::Failure for CliError {
    fn exit_code(&self) -> ExitCode {
        match self {
            Self::Io { source, .. } => source.kind().into(),
            Self::MissingHome | Self::Log(_) => ExitCode::Usage,
            Self::Transport(_) => ExitCode::Unavailable,
            Self::Deployment(error) => deployment(error),
        }
    }

    fn next_command(&self) -> Option<String> {
        let Self::Deployment(error) = self else { return None };
        let arguments = match error.recovery()? {
            Recovery::Unlock(unit) => format!("state unlock {unit}"),
            Recovery::Reapply(environment) => format!("apply {environment}"),
            Recovery::Replan => "plan <environment>".to_owned(),
            Recovery::ResumeRetirement => "destroy <environment>".to_owned(),
            Recovery::VerifyBackup => "backup list <environment>".to_owned(),
            Recovery::InspectState => "state inspect <environment>".to_owned(),
            Recovery::RepairState => "state repair <environment>".to_owned(),
        };
        Some(format!("{} {arguments}", env!("CARGO_BIN_NAME")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENGINE]

fn deployment(error: &DeploymentError) -> ExitCode {
    match error {
        DeploymentError::Io { operation: Operation::Count, .. } | DeploymentError::Session { source: LeaseError::Process { .. }, .. } => ExitCode::OsErr,
        DeploymentError::Io { source, .. } | DeploymentError::File(source) | DeploymentError::Terminal(TerminalError { source, .. }) => source.kind().into(),
        DeploymentError::Definition(source) => definition(source),
        DeploymentError::Delivery(source) => delivery(source),
        DeploymentError::Observation(source) => observation(source),
        DeploymentError::Store(source) => state(source),
        DeploymentError::Backup(BackupError::Repository(source)) => repository(source),
        DeploymentError::Account(source) => account(source),
        DeploymentError::Ssh(source) => ssh(source),
        DeploymentError::Resources(errors) => project(&errors.first().1),
        DeploymentError::Driver(errors) => driver(errors.first()),
        DeploymentError::Observations(errors) => errors.iter().map(deployment).max_by_key(|&code| (severity(code), u8::from(code))).unwrap_or(ExitCode::Unavailable),
        DeploymentError::Networks(errors) | DeploymentError::Machines(errors) => deployment(&errors.first().1),
        DeploymentError::Assets(errors) => deployment(&errors.first().1),
        DeploymentError::Cleanup { source, .. } => deployment(source),
        DeploymentError::Session { exchange: Exchange::Serve, source: LeaseError::Locked { .. } } | DeploymentError::Ended { .. } => ExitCode::TempFail,
        DeploymentError::Session { .. } => ExitCode::Protocol,
        DeploymentError::Encode(_) | DeploymentError::Undrawn { .. } => ExitCode::Software,
        DeploymentError::Destination { .. } | DeploymentError::Absent { .. } | DeploymentError::Stranger { .. } | DeploymentError::FileState { .. } => ExitCode::Usage,
        DeploymentError::Unset(_) | DeploymentError::Packages(PackageError::Ambiguous(_) | PackageError::Path(_)) => ExitCode::Config,
        DeploymentError::Backup(BackupError::NoArchive(_)) => ExitCode::NoInput,
        DeploymentError::Decode(_)
        | DeploymentError::Rollback(_)
        | DeploymentError::AppOption { .. }
        | DeploymentError::Unsupported { .. }
        | DeploymentError::Refused { .. }
        | DeploymentError::Unexposed { .. } => ExitCode::DataErr,
        _ => ExitCode::Unavailable,
    }
}

const fn severity(code: ExitCode) -> u8 {
    match code {
        ExitCode::Software => 5,
        ExitCode::Usage | ExitCode::Config | ExitCode::DataErr | ExitCode::NoPerm => 4,
        ExitCode::TempFail | ExitCode::IoErr | ExitCode::OsErr => 3,
        ExitCode::Ok => 0,
        _ => 2,
    }
}

fn definition(error: &DefinitionError) -> ExitCode {
    match error {
        DefinitionError::Missing => ExitCode::NoInput,
        DefinitionError::Read(source) | DefinitionError::Workspace(source) => source.kind().into(),
        DefinitionError::Start { .. } => ExitCode::Unavailable,
        DefinitionError::Malformed { .. } | DefinitionError::Refused(_) => ExitCode::DataErr,
        DefinitionError::Ambiguous | DefinitionError::Failed { .. } | DefinitionError::Unwritten { .. } | DefinitionError::Positions { .. } => ExitCode::Config,
    }
}

fn delivery(error: &DeliveryError) -> ExitCode {
    match error {
        DeliveryError::GitHub(GitHubError::Origin | GitHubError::InvalidBranch(_))
        | DeliveryError::Repository
        | DeliveryError::Environment
        | DeliveryError::Runner
        | DeliveryError::PreviewSettings => ExitCode::Usage,
        DeliveryError::UnrecordedRelease => ExitCode::NoInput,
        DeliveryError::RevisionAdvanced | DeliveryError::Preview(PreviewError::Expired(_) | PreviewError::Changed(_)) => ExitCode::TempFail,
        DeliveryError::Event(_) | DeliveryError::EventPayload(_) => ExitCode::Protocol,
        DeliveryError::CheckoutBackend { .. } => ExitCode::DataErr,
        DeliveryError::Preview(PreviewError::Store(source)) => state(source),
        DeliveryError::Preview(PreviewError::Deployment(source)) => deployment(source),
        DeliveryError::GitHub(_) | DeliveryError::Preview(_) => ExitCode::Unavailable,
    }
}

fn observation(error: &Failure) -> ExitCode {
    match error {
        Failure::Io(source) | Failure::Export(export::DeliveryError::Encode(source)) => source.kind().into(),
        Failure::Environment => ExitCode::Usage,
        Failure::Export(export::DeliveryError::Setting { .. }) => ExitCode::Config,
        Failure::Telemetry(StoreError::Open { .. } | StoreError::Database(_))
        | Failure::Monitoring(zirbana_monitoring::storage::StoreError::Open { .. } | zirbana_monitoring::storage::StoreError::Database(_)) => ExitCode::IoErr,
        Failure::Telemetry(StoreError::ReadOnly) | Failure::Monitoring(zirbana_monitoring::storage::StoreError::ReadOnly) | Failure::NotificationPayload(_) => ExitCode::Software,
        Failure::Telemetry(_) | Failure::Monitoring(_) | Failure::Probe(_) | Failure::Objective(_) | Failure::Period { .. } | Failure::Export(export::DeliveryError::Size { .. }) => ExitCode::DataErr,
        Failure::Export(export::DeliveryError::ContentType { .. } | export::DeliveryError::Response(_) | export::DeliveryError::Json(_) | export::DeliveryError::Count { .. }) => ExitCode::Protocol,
        _ => ExitCode::Unavailable,
    }
}

fn state(error: &StateFailure) -> ExitCode {
    match error {
        StateFailure::Independent(errors) => state(errors.first()),
        StateFailure::Unreleased { source, .. } => state(source),
        StateFailure::Io(source) => source.kind().into(),
        StateFailure::Setting { .. } | StateFailure::EmptyKey | StateFailure::InvalidKey { .. } => ExitCode::Config,
        StateFailure::Seal(_) | StateFailure::Encode(_) | StateFailure::FileTask(_) => ExitCode::Software,
        StateFailure::Untagged { .. } => ExitCode::Protocol,
        StateFailure::Answered { status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, .. } => ExitCode::NoPerm,
        StateFailure::Held { .. }
        | StateFailure::Changed { .. }
        | StateFailure::Stale { .. }
        | StateFailure::FileHeld { .. }
        | StateFailure::Recorded { .. }
        | StateFailure::PendingRelease { .. }
        | StateFailure::Answered { status: StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED, .. } => ExitCode::TempFail,
        StateFailure::Answered { status, .. } if *status != StatusCode::NOT_FOUND => ExitCode::Unavailable,
        StateFailure::Broken { .. } | StateFailure::Exchanged { .. } => ExitCode::Unavailable,
        _ => ExitCode::DataErr,
    }
}

fn project(error: &ProjectError) -> ExitCode {
    match error {
        ProjectError::Project { source, .. } => source.kind().into(),
        ProjectError::Tool { cause: ToolFailure::Unavailable(_), .. } => ExitCode::Unavailable,
        ProjectError::Tool { cause: ToolFailure::Output(_) | ToolFailure::Input(_) | ToolFailure::Incomplete(_), .. } => ExitCode::Software,
        ProjectError::Shared { .. } | ProjectError::PythonShadow { .. } => ExitCode::CantCreat,
        _ => ExitCode::DataErr,
    }
}

// --- [PROVIDERS]

fn account(error: &AccountError) -> ExitCode {
    match error {
        _ if matches!(error.status(), Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => ExitCode::NoPerm,
        AccountError::MissingCredential { .. } | AccountError::Unavailable { .. } | AccountError::Dns(DnsError::MissingZoneAccount(_)) => ExitCode::Config,
        AccountError::Provider(source) | AccountError::Secrets(SecretStoreError::Provider(source)) | AccountError::Dns(DnsError::Provider(source)) => provider(source),
        AccountError::Dns(DnsError::Incomplete(_)) => ExitCode::Protocol,
        AccountError::Dns(DnsError::Protocol { .. } | DnsError::Partial { .. }) => ExitCode::Unavailable,
        AccountError::Dns(_) | AccountError::Secrets(_) => ExitCode::DataErr,
    }
}

fn provider(error: &ProviderError) -> ExitCode {
    match error {
        ProviderError::Client(_) => ExitCode::Software,
        ProviderError::Request { .. } | ProviderError::Configuration { .. } => ExitCode::Config,
        ProviderError::Unconfirmed(source) => provider(source),
        ProviderError::Incomplete { .. } | ProviderError::Undecoded { .. } | ProviderError::Pagination { .. } => ExitCode::Protocol,
        ProviderError::Ambiguous { .. } => ExitCode::DataErr,
        ProviderError::Sdk { .. } | ProviderError::Exchange { .. } | ProviderError::Answered { .. } => ExitCode::Unavailable,
    }
}

// --- [DATA]

fn postgres(error: &PostgresError) -> ExitCode {
    match error {
        PostgresError::Independent(errors) => postgres(errors.first()),
        PostgresError::Rollback { source, .. } => postgres(source),
        PostgresError::Session { source, .. } => query(source),
        PostgresError::Drift { source: DriftError::Query(source), .. } => query(source),
        PostgresError::SessionOptions => ExitCode::Config,
        PostgresError::Configuration(SettingsError::NotLoaded(_)) => ExitCode::Unavailable,
        PostgresError::Configuration(SettingsError::Decode(_)) | PostgresError::Schema(schema::DefinitionError::Decode { .. }) => ExitCode::Protocol,
        PostgresError::Schema(schema::DefinitionError::Io(source)) => source.kind().into(),
        PostgresError::Schema(schema::DefinitionError::Folder { source, .. }) => source.io_error().map_or(ExitCode::DataErr, |source| source.kind().into()),
        PostgresError::Restore(RestoreError::Different(differences)) => match differences.first() {
            InventoryDifference::Empty(_) | InventoryDifference::Decode { .. } | InventoryDifference::Duplicate { .. } => ExitCode::Protocol,
            _ => ExitCode::DataErr,
        },
        _ => ExitCode::DataErr,
    }
}

fn query(error: &sqlx::Error) -> ExitCode {
    match error {
        sqlx::Error::Database(source) => match source.code().as_deref() {
            Some(code) if code == "42501" || code.starts_with("28") => ExitCode::NoPerm,
            Some(code) if ["22", "23", "42"].iter().any(|class| code.starts_with(class)) => ExitCode::DataErr,
            _ => ExitCode::Unavailable,
        },
        sqlx::Error::Configuration(_) => ExitCode::Config,
        sqlx::Error::InvalidArgument(_) => ExitCode::DataErr,
        sqlx::Error::Protocol(_) | sqlx::Error::ColumnNotFound(_) | sqlx::Error::ColumnIndexOutOfBounds { .. } | sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_) => ExitCode::Protocol,
        _ => ExitCode::Unavailable,
    }
}

const fn queues(error: &JobsError) -> ExitCode {
    match error {
        JobsError::UnexpectedReply => ExitCode::Protocol,
        JobsError::CommitUnknown { .. } | JobsError::SendUnconfirmed { .. } | JobsError::WorkerStopped { .. } => ExitCode::Unavailable,
        _ if error.is_transient() => ExitCode::Unavailable,
        _ => ExitCode::DataErr,
    }
}

fn valkey(error: &ValkeyError) -> ExitCode {
    match error {
        ValkeyError::Independent(errors) => valkey(errors.first()),
        ValkeyError::Connection { source, .. } | ValkeyError::Command { source, .. } => match source.kind() {
            ErrorKind::AuthenticationFailed | ErrorKind::Server(ServerErrorKind::NoPerm) => ExitCode::NoPerm,
            ErrorKind::InvalidClientConfig => ExitCode::Config,
            ErrorKind::Parse | ErrorKind::UnexpectedReturnType => ExitCode::Protocol,
            _ => ExitCode::Unavailable,
        },
    }
}

fn object_storage(error: &StorageError) -> ExitCode {
    match error {
        StorageError::Independent(errors) => object_storage(errors.first()),
        StorageError::Rejected { status: Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN), .. } => ExitCode::NoPerm,
        StorageError::Rejected { code: Some(code), .. } if code.starts_with("ExpiredToken") => ExitCode::NoPerm,
        StorageError::Rejected { .. } | StorageError::Unconfirmed { .. } => ExitCode::Unavailable,
        StorageError::Incomplete { .. } | StorageError::Decode { .. } => ExitCode::Protocol,
        StorageError::Input { .. } | StorageError::Configuration { .. } | StorageError::Expiration { .. } | StorageError::PublicPolicy { .. } => ExitCode::DataErr,
    }
}

fn repository(error: &RepositoryError) -> ExitCode {
    match error {
        RepositoryError::Missing { .. } => ExitCode::NoInput,
        RepositoryError::Metadata { .. } => ExitCode::DataErr,
        RepositoryError::Encode(_) => ExitCode::Software,
        RepositoryError::Retention(errors) => errors.first().map_or(ExitCode::Unavailable, object_storage),
        RepositoryError::Storage(source) => object_storage(source),
        RepositoryError::File(source) => source.kind().into(),
    }
}

const fn routes(error: &RouteError) -> ExitCode {
    match error {
        RouteError::Encode(_) | RouteError::Rule(_) => ExitCode::Software,
        RouteError::Decode(_) | RouteError::Text(_) => ExitCode::Protocol,
        _ => ExitCode::DataErr,
    }
}

// --- [HOSTS]

fn driver(error: &DriverError) -> ExitCode {
    match error {
        DriverError::SchemaApply { source, .. } | DriverError::HelperCleanup { source, .. } => driver(source),
        DriverError::Docker(source) => docker(source),
        DriverError::Image(source) => image(source),
        DriverError::Registry(source) => registry(source),
        DriverError::Lima(source) => lima(source),
        DriverError::Service(source) => service(source),
        DriverError::Machine(source) => machine(source),
        DriverError::DockerPreparation(PreparationError { source, .. }) => machine(source),
        DriverError::Io(source) => source.kind().into(),
        DriverError::Postgres(source) => postgres(source),
        DriverError::Queues { source, .. } => queues(source),
        DriverError::Valkey(source) => valkey(source),
        DriverError::ObjectStorage(source) => object_storage(source),
        DriverError::ReverseProxy(source) => routes(source),
        DriverError::Record(RecordError::Tenants { .. }) => ExitCode::Software,
        DriverError::Plan(_) | DriverError::Record(_) => ExitCode::DataErr,
        _ => ExitCode::Unavailable,
    }
}

fn machine(error: &MachineError) -> ExitCode {
    match error {
        MachineError::Malformed { .. } => ExitCode::Protocol,
        MachineError::Timeout { .. } => ExitCode::TempFail,
        MachineError::Ssh(source) => ssh(source),
        MachineError::Io(source) | MachineError::Start { source, .. } => source.kind().into(),
        _ => ExitCode::Unavailable,
    }
}

fn service(error: &ServiceError) -> ExitCode {
    match error {
        ServiceError::Machine(source) => machine(source),
        ServiceError::Several { failures } => service(failures.first()),
        ServiceError::Interrupted { .. } => ExitCode::TempFail,
        ServiceError::Status { .. } => ExitCode::Protocol,
        ServiceError::Encode { .. } => ExitCode::Software,
        ServiceError::Unsupported { .. } | ServiceError::Overridden { .. } | ServiceError::DependencyCycle { .. } | ServiceError::Duplicate { .. } | ServiceError::ForeignJournal { .. } =>
            ExitCode::DataErr,
        ServiceError::NotReady { .. } | ServiceError::FailedDependencies { .. } | ServiceError::Lingering { .. } | ServiceError::Stalled { .. } => ExitCode::Unavailable,
    }
}

fn ssh(error: &SshError) -> ExitCode {
    match error {
        SshError::HostKey { .. } | SshError::HostIdentity { .. } | SshError::Login { .. } | SshError::Agent { .. } => ExitCode::NoPerm,
        SshError::PrivateKey { .. } | SshError::CallerStream { .. } => ExitCode::Config,
        SshError::Command(_) | SshError::EmptyCommand | SshError::StreamPath { .. } => ExitCode::Usage,
        SshError::ShellIo { source, .. } => source.source.kind().into(),
        SshError::BoundPort { .. } | SshError::ExitRange { .. } | SshError::FileLength { .. } => ExitCode::Protocol,
        _ => ExitCode::Unavailable,
    }
}

// --- [CONTAINERS]

fn docker(error: &DockerError) -> ExitCode {
    match error {
        DockerError::Io(source) | DockerError::Unreachable { source, .. } => source.kind().into(),
        DockerError::Ssh(source) => ssh(source),
        DockerError::Registry(source) => registry(source),
        DockerError::Cleanup { failure, .. } => docker(failure),
        DockerError::Conflict(_) => ExitCode::CantCreat,
        DockerError::UnsupportedHost { .. } | DockerError::DependencyCycle { .. } | DockerError::Unretainable { .. } | DockerError::SharedUpload { .. } | DockerError::SharedNetwork { .. } =>
            ExitCode::Config,
        DockerError::Encode(_) => ExitCode::Software,
        DockerError::Exited { .. } | DockerError::Deadline(_) | DockerError::InvalidPath { .. } | DockerError::NotRegularFile { .. } => ExitCode::DataErr,
        DockerError::PortAllocated { .. } | DockerError::Renewed { .. } | DockerError::TimedOut { .. } | DockerError::ImageChanged { .. } => ExitCode::TempFail,
        DockerError::Missing { .. } | DockerError::Address { .. } | DockerError::Decode { .. } | DockerError::OutputLimit { .. } | DockerError::SocketTable { .. } => ExitCode::Protocol,
        _ => ExitCode::Unavailable,
    }
}

fn registry(error: &RegistryError) -> ExitCode {
    match error {
        RegistryError::Io(source) => source.kind().into(),
        _ if error.is_unauthorized() => ExitCode::NoPerm,
        _ if error.is_rate_limited() => ExitCode::TempFail,
        _ if error.is_missing() => ExitCode::DataErr,
        RegistryError::Client { .. } | RegistryError::Credential { .. } => ExitCode::Config,
        RegistryError::Request { .. } => ExitCode::Unavailable,
        _ => ExitCode::Protocol,
    }
}

fn lima(error: &LimaError) -> ExitCode {
    match error {
        LimaError::Io(source) | LimaError::Start { source, .. } => source.kind().into(),
        LimaError::Restart { failure, .. } => lima(failure),
        LimaError::UnsupportedPlatform | LimaError::SocketPath { .. } | LimaError::SearchPath { .. } => ExitCode::Config,
        LimaError::Installing { .. } => ExitCode::TempFail,
        LimaError::Decode { .. } => ExitCode::Protocol,
        LimaError::Encode(_) => ExitCode::Software,
        _ => ExitCode::Unavailable,
    }
}

fn image(error: &BuildError) -> ExitCode {
    match error {
        BuildError::Io(source) | BuildError::Source(SourceError::Io(source) | SourceError::Start { source, .. }) => source.kind().into(),
        BuildError::Docker(source) => docker(source),
        BuildError::Registry(source) => registry(source),
        BuildError::NoDigest { .. } => ExitCode::Protocol,
        BuildError::Solve { .. } | BuildError::Connection { .. } => ExitCode::Unavailable,
        BuildError::Source(_) | BuildError::Ecosystem(_) => ExitCode::DataErr,
    }
}
