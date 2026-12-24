# [DEPLOYMENT]

`zirbana-deployment` inspects a local or named environment and applies a backend definition. A caller can preview a change without starting a deployment.

```rust
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::{Target, inspect};
use zirbana_deployment::{Definition, DeploymentError};

async fn preview(host: &Host, environment: &Target) -> Result<String, DeploymentError> {
    let run = Run::new("plan", host.started).with_signals()?;
    let definition = Definition::load(&run, host).await?;
    let plan = inspect(&run.within(definition.document().timeout), definition.document(), environment, host).await?;
    Ok(plan.to_string())
}
```

`Host` identifies the project directory, user home, engine executable and program search path. `Run` holds the cancellation, time limit and concurrency limit of one request. Clone it to share them between operations. Choose `Target::Local` for this computer or `Target::Named` for an environment in the definition.

- `inspect` returns a report. Use `Plan::partial()` to distinguish incomplete observations
- `rollout::apply` plans and applies a change from the document
- `plan::Proposal::prepare` keeps a named deployment in memory. Read `report()` and consume the proposal with `apply` in the same process
- Save [supported deployments](../../../cli/README.md) from `Plan::executable`. Read as `plan::Executable` and call `apply` to start or resume
- `rollback` and `retirement` support saved plans. `continuity` archives and restores data separately
- `requests::Connect` opens a shell or service client. `metrics` samples machines, containers and services

After an interruption, inspect `DeploymentError::recovery()`. A provider can accept a request before the engine receives its reply. When ownership remains uncertain, recover the recorded request before ordering another resource. Only release a claim once the previous writer has stopped.
