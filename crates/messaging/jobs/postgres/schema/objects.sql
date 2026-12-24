with declarations (position, kind, entries) as (
    values
        (1, 'type', array[
            ['job_state', $ddl$create type jobs.job_state as enum ('waiting', 'done', 'dead');$ddl$],
            ['dead_letter_cause', $ddl$create type jobs.dead_letter_cause as enum ('failed', 'attempts', 'diverged');$ddl$],
            ['lease_status', $ddl$create type jobs.lease_status as enum ('applied', 'busy', 'lost');$ddl$],
            ['operation_kind', $ddl$create type jobs.operation_kind as enum ('step', 'sleep', 'wait');$ddl$],
            ['step_status', $ddl$create type jobs.step_status as enum ('pending', 'completed');$ddl$],
            ['relay_outcome', $ddl$create type jobs.relay_outcome as enum ('job', 'merged', 'signal');$ddl$],
            ['headers', $ddl$create domain jobs.headers as jsonb check (jsonb_typeof(value) = 'object' and not value @? '$.* ? (@.type() != "string")');$ddl$]
        ]),
        (2, 'table', array[
            ['installation', $ddl$create table jobs.installation (
                one              boolean primary key default true check (one),
                origin           uuid not null default uuidv7(),
                restore_window   interval not null default '0',
                floor_sampled_at timestamptz,
                floor_writers    text[]
            );$ddl$],
            ['queue', $ddl$create table jobs.queue (
                name                  text primary key,
                stream                boolean not null default false,
                remote_app            text,
                remote_database       jsonb,
                retention             interval not null default '7 days',
                remote_restore_window interval not null default '0',
                visible_from          timestamptz not null default '-infinity',
                senders               text[] not null default '{}',
                pruned_through        bigint not null default 0,
                receipts_pruned_through bigint not null default 0,
                last_scheduled_at     timestamptz,
                paused                boolean not null default false,
                retired               boolean not null default false
            );$ddl$],
            ['schedule', $ddl$create table jobs.schedule (
                queue             text not null references jobs.queue(name),
                name              text not null,
                last_scheduled_at timestamptz not null,
                primary key (queue, name)
            );$ddl$],
            ['job', $ddl$create table jobs.job (
                id              uuid primary key,
                queue           text not null,
                message         json not null,
                headers         jobs.headers not null default '{}',
                key             text,
                state           jobs.job_state not null default 'waiting',
                attempt         int not null default 0 check (attempt >= 0),
                delivery        uuid,
                lease_until     timestamptz,
                lease_version   text,
                run_version     text,
                replayed        int not null default 0,
                visible_at      timestamptz not null,
                enqueued_at     timestamptz not null,
                finished_at     timestamptz,
                dead_cause      jobs.dead_letter_cause,
                cancelled       boolean not null default false,
                stream_group    text not null default '',
                stream_position bigint,
                ordering_key    text,
                check ((stream_group = '') = (stream_position is null)),
                check ((delivery is null) = (lease_until is null)),
                check (state = 'waiting' or delivery is null),
                check ((state = 'waiting') = (finished_at is null)),
                check ((state = 'dead') = (dead_cause is not null))
            );$ddl$],
            ['attempt_result', $ddl$create table jobs.attempt_result (
                job         uuid not null,
                delivery    uuid not null,
                disposition text not null,
                delay       interval,
                recorded_at timestamptz not null default statement_timestamp(),
                primary key (job, delivery)
            );$ddl$],
            ['worker_version', $ddl$create table jobs.worker_version (
                queue           text not null,
                version         text not null,
                first_leased_at timestamptz not null,
                primary key (queue, version)
            );$ddl$],
            ['workflow_step', $ddl$create table jobs.workflow_step (
                job      uuid not null references jobs.job on delete cascade,
                position int not null,
                kind     jobs.operation_kind not null,
                name     text not null,
                status   jobs.step_status not null,
                deadline timestamptz,
                result   jsonb,
                primary key (job, position),
                check ((status = 'completed') = (result is not null)),
                check (kind = 'step' or deadline is not null)
            );$ddl$],
            ['signal', $ddl$create table jobs.signal (
                queue   text not null,
                name    text not null,
                payload jsonb not null,
                sent_at timestamptz not null default clock_timestamp(),
                primary key (queue, name)
            );$ddl$],
            ['outbox', $ddl$create table jobs.outbox (
                position          bigint generated always as identity,
                id                uuid primary key,
                queue             text not null,
                message           json not null,
                headers           jobs.headers not null default '{}',
                key               text,
                signal            text,
                delay             interval,
                sent_at           timestamptz not null default clock_timestamp(),
                digest            bytea not null,
                acknowledged_at   timestamptz,
                accepted_position bigint,
                conflicted_at     timestamptz,
                check (acknowledged_at is null or conflicted_at is null)
            );$ddl$],
            ['inbox_position', $ddl$create table jobs.inbox_position (
                origin   uuid primary key,
                position bigint not null default 0
            );$ddl$],
            ['inbox', $ddl$create table jobs.inbox (
                id              uuid not null,
                origin          uuid not null,
                queue           text not null,
                outbox_position bigint not null,
                digest          bytea not null,
                job             uuid,
                outcome         jobs.relay_outcome not null,
                position        bigint not null,
                primary key (id, origin)
            );$ddl$],
            ['stream', $ddl$create table jobs.stream (
                name            text primary key,
                number          int generated always as identity unique,
                next_position   bigint not null default 0,
                partition_size  bigint not null check (partition_size > 0),
                max_bytes       bigint,
                dropped_records bigint not null default 0
            );$ddl$],
            ['stream_buffer', $ddl$create table jobs.stream_buffer (
                id      uuid primary key,
                stream  text not null,
                key     text,
                payload json not null,
                headers jobs.headers not null default '{}',
                sent_at timestamptz not null
            );$ddl$],
            ['stream_record', $ddl$create table jobs.stream_record (
                stream   text not null,
                position bigint not null,
                id       uuid not null,
                key      text,
                sent_at  timestamptz not null,
                payload  json not null,
                headers  jobs.headers not null,
                primary key (stream, position)
            ) partition by range (stream, position);$ddl$],
            ['stream_partition', $ddl$create table jobs.stream_partition (
                stream         text not null,
                first_position bigint not null,
                end_position   bigint not null,
                relation       regclass not null,
                primary key (stream, first_position)
            );$ddl$],
            ['consumer_group', $ddl$create table jobs.consumer_group (
                stream          text not null,
                name            text not null,
                position        bigint not null,
                dropped_records bigint not null default 0,
                primary key (stream, name)
            );$ddl$]
        ])
)
select entries[ordinal][2] as sql, kind, entries[ordinal][1] as name
from declarations cross join lateral generate_subscripts(entries, 1) as item(ordinal)
order by position, ordinal
