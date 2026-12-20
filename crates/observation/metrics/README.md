# Workload observation and telemetry

`zirbana-metrics` reads workloads, exports native OpenTelemetry batches, and evaluates availability.

- Use `docker::observe` with a Bollard client, a container ID, and the state and network mode from discovery. A result includes the sample status and any independent inspection failure. Use `Measurements::metrics` for OTLP metrics.
- Use `postgres::Postgres::observe` with a SQLx PostgreSQL executor. The snapshot includes role visibility, activity, blockers, prepared transactions, and replication. Use `Postgres::metrics` for OTLP metrics.
- Send native metrics, logs, and traces with `otlp::Collector::send`. Configure a destination directly or load standard OTLP environment variables with `Collector::from_env`. Delivery distinguishes acceptance, warnings, partial rejection, and transport errors.
- Group native exception logs and span events with `exceptions::exceptions`.

The default features enable Docker and PostgreSQL samplers. Disable default features to use telemetry and availability independently of sampling.

Enable `history` to store batches in SQLite under age, count, and byte limits. Use `History::record` with an optional durable identity, and query by time, signal, resource attributes, or trace. Logs without source and observed times use receipt time. `History::probes` returns observations for a named probe at one vantage point.

Use `availability::Probe` with a caller-owned HTTP client. `Objective::report` evaluates completed cadence slots and requires complete coverage to calculate an error rate. An optional `Alert` compares error budget consumption across two windows.
