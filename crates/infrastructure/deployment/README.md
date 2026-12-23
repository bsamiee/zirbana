# Deployment operations

`zirbana-deployment` plans and applies a company's backend from one definition, on this computer or on named machines. It builds images, places workloads, runs services and routes, keeps state, and rolls back, backs up and observes what it deployed.

```rust
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::{Target, inspect};
use zirbana_deployment::{Definition, DeploymentError};

async fn preview(host: &Host, environment: &Target) -> Result<String, DeploymentError> {
    let mut run = Run::new("plan", host.started).with_signals()?;
    let definition = Definition::load(&mut run, host, None).await?;
    let plan = inspect(&mut run, definition.document(), environment, host).await?;
    Ok(plan.to_string())
}
```

`Host` names the definition's folder, the caller's home, the engine executable and the program search path. The engine executable starts sessions, timers and backups. `Run` holds one request's start, signals and timeout. `Target::Local` is this computer, `Target::Named` an environment of the definition.

- `Definition::load` evaluates a project in its own language, and every operation takes the resulting document
- `Plan::partial` is true where a system could not be read
- `rollout::apply` applies an environment. `plan::Proposal` holds the plan of a named one for review and applies it afterwards
- `rollback`, `retirement` and `continuity` return to a release, remove what left the definition, and archive and restore databases
- `access` opens a shell, a service client or a container's output. `metrics` samples machines, containers and services
- `DeploymentError::recovery` names the operation that continues after a failure

State keeps each request before it is sent, so the next `apply` continues an interrupted one. Release another controller's claim only after it stopped.
