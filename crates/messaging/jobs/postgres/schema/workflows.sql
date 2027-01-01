-- --- [TYPES] ---------------------------------------------------------------------------

create type jobs.operation_kind as enum ('step', 'effect', 'sleep', 'wait', 'completion');

create table jobs.workflow_step (
    job      uuid not null references jobs.job on delete cascade,
    step     uuid not null,
    parent   uuid,
    kind     jobs.operation_kind not null,
    name     text not null,
    delivery uuid not null,
    deadline timestamptz,
    result   jsonb,
    receipt  text,
    primary key (job, step),
    check ((kind in ('sleep', 'wait')) = (deadline is not null)),
    check (kind = 'effect' or receipt is null)
);

create index workflow_step_waiting on jobs.workflow_step (name) where kind = 'wait' and result is null;
create index workflow_step_pending on jobs.workflow_step (job) where kind = 'effect' and result is null;
create index workflow_step_parent on jobs.workflow_step (job, (coalesce(parent, job)));

create view jobs.pending_effect as select s.* from jobs.workflow_step s where s.kind = 'effect' and s.result is null;

create table jobs.signal (
    queue      text not null,
    name       text not null,
    payload    jsonb not null,
    sent_at    timestamptz not null,
    expires_at timestamptz not null,
    primary key (queue, name)
);

create index signal_expiry on jobs.signal (expires_at);

-- --- [OPERATIONS] ----------------------------------------------------------------------

create function jobs.open_operation(id uuid, delivery uuid) returns void begin atomic
    select jobs.refuse('JB001', format('delivery %s of job %s no longer holds its lease', open_operation.delivery, open_operation.id))
        where not exists (select from jobs.job j where j.id = open_operation.id and j.delivery = open_operation.delivery);
    select jobs.prepare_write(), set_config('idle_in_transaction_session_timeout', '0', true), set_config('transaction_timeout', '0', true);
end;

create function jobs.unread_steps(id uuid, delivery uuid, parent uuid) returns boolean language plpgsql stable as $$
begin
    return exists (select from jobs.workflow_step s where s.job = unread_steps.id and coalesce(s.parent, s.job) = coalesce(unread_steps.parent, unread_steps.id)
        and (s.delivery <> unread_steps.delivery or s.result is null));
end $$;

create function jobs.record_step(id uuid, delivery uuid, step_id uuid, kind jobs.operation_kind, name text, parent uuid, result jsonb, delay interval, receipt text) returns json
    language plpgsql set lock_timeout = '1s' as $$
#variable_conflict use_variable
declare
    held jobs.job;
    met jobs.workflow_step;
    clock constant timestamptz := jobs.now();
    due timestamptz;
    is_signalling boolean;
    recorded jsonb;
    known_receipt text;
    suspends constant boolean := kind in ('sleep', 'wait');
begin
    select j.* into held from jobs.job j where j.id = id for update;
    if kind = 'completion' then
        return case when held.settled = delivery and held.outcome = 'done' then json_object('recorded': null) else json_object('opened': json_object('key': step_id, 'unknown': false)) end;
    elsif suspends and held.settled = delivery and held.outcome is null then
        return null;
    end if;
    perform jobs.open_operation(id, delivery);
    select s.* into met from jobs.workflow_step s where s.job = id and s.step = step_id;
    perform jobs.refuse('JB004', format('job %s cannot resume step %s with this workflow', id, name))
        where parent is not null and not exists (
                select from jobs.workflow_step p where p.job = id and p.step = parent and p.delivery = delivery and p.kind = 'step' and p.result is null)
           or met.kind <> kind
           or met.job is null and not suspends and exists (select from jobs.pending_effect p where p.job = id and p.name = name and p.delivery <> delivery)
           or met.result is null and result is not null and jobs.unread_steps(id, delivery, step_id);
    due := coalesce(met.deadline, clock + delay);
    is_signalling := kind = 'wait' and not pg_try_advisory_xact_lock_shared(jobs.lock_id('signal', held.queue, name));
    recorded := coalesce(met.result, result,
        (select json_object('signal': s.payload returning jsonb) from jobs.signal s where kind = 'wait' and s.queue = held.queue and s.name = name and s.sent_at <= due),
        case when due <= clock and not is_signalling then case kind when 'sleep' then 'true' else '"timeout"' end::jsonb end);
    insert into jobs.workflow_step as s (job, step, parent, kind, name, delivery, deadline, result, receipt)
        values (id, step_id, parent, kind, name, delivery, due, recorded, receipt)
        on conflict (job, step) do update set delivery = excluded.delivery, result = excluded.result, receipt = coalesce(case when s.result is null then excluded.receipt end, s.receipt)
        returning s.receipt into known_receipt;
    update jobs.job j set run_version = j.lease_version where j.id = id and met.job is null and not j.routed and j.run_version is distinct from j.lease_version;
    if recorded is null and suspends then
        update jobs.job j set attempt = j.attempt - 1, settled = j.delivery, delivery = null, suspended = true,
                              visible_at = greatest(clock, least(case when is_signalling then clock + interval '1 second' else due end, j.deadline))
        where j.id = id returning j.visible_at into due;
        perform jobs.notify_workers(held.queue) where due < held.visible_at or held.ordering_key is not null;
        return null;
    end if;
    return case when recorded is null then json_object('opened': json_object('key': step_id, 'unknown': met.job is not null, 'receipt': known_receipt))
                else json_object('recorded': recorded returning json) end;
end $$;

create function jobs.finish_step(id uuid, delivery uuid, step_id uuid, result jsonb) returns void begin atomic
    select from jobs.job j where j.id = finish_step.id for update;
    select jobs.open_operation(finish_step.id, finish_step.delivery);
    select jobs.refuse('JB004', format('delivery %s did not read all children of step %s', finish_step.delivery, step_id)) where jobs.unread_steps(finish_step.id, finish_step.delivery, step_id);
    with finished as (
        update jobs.workflow_step s set result = coalesce(finish_step.result, 'null')
            where s.job = finish_step.id and s.delivery = finish_step.delivery and s.step = step_id and s.kind = 'step' and s.result is null returning s.step
    )
    select jobs.refuse('JB004', format('delivery %s no longer owns unrecorded step %s', finish_step.delivery, step_id)) where not exists (select from finished);
end;
