create type jobs.job_state as enum ('waiting', 'done', 'dead');
create type jobs.dead_letter_cause as enum ('failed', 'attempts', 'diverged');
create type jobs.lease_status as enum ('applied', 'busy', 'lost');
create type jobs.operation_kind as enum ('step', 'sleep', 'wait');
create type jobs.step_status as enum ('pending', 'completed');
create type jobs.relay_outcome as enum ('job', 'merged', 'signal');
create domain jobs.headers as jsonb check (jsonb_typeof(value) = 'object' and not value @? '$.* ? (@.type() != "string")');
