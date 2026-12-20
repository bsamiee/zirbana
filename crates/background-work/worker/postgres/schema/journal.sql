create or replace function zirbana.recorded(got zirbana.job, kind zirbana.kind, name text) returns zirbana.op language plpgsql stable as $$
declare
    met zirbana.op;
begin
    select * into met from zirbana.op o where o.job = got.id and o.ordinal = got.replayed + 1;
    if found and (met.kind <> recorded.kind or met.name <> recorded.name) then
        raise exception 'job % meets % %, where its run recorded % %', got.id, recorded.kind, recorded.name, met.kind, met.name
            using errcode = 'ZW004',
                  detail = jsonb_build_object('recorded', jsonb_build_object('kind', met.kind, 'name', met.name),
                                              'met', jsonb_build_object('kind', recorded.kind, 'name', recorded.name))::text;
    end if;
    return met;
end $$;

create or replace function zirbana.journal(got zirbana.job, kind zirbana.kind, name text, deadline timestamptz, outcome jsonb) returns void language sql as $$
    insert into zirbana.op (job, ordinal, kind, name, phase, deadline, outcome)
        values (journal.got.id, journal.got.replayed + 1, journal.kind, journal.name, case when journal.outcome is null then 'pending' else 'completed' end::zirbana.phase,
                journal.deadline, journal.outcome)
        on conflict (job, ordinal) do update set phase = excluded.phase, outcome = excluded.outcome;
    update zirbana.job j set run_version = j.lease_version where j.id = journal.got.id and j.run_version is null;
    update zirbana.job j set replayed = j.replayed + 1 where j.id = journal.got.id and journal.outcome is not null;
$$;

create or replace function zirbana.suspend(job uuid, due timestamptz) returns void language sql as $$
    update zirbana.job j set visible_at = greatest(suspend.due, zirbana.visible(null)), delivery = null, lease_until = null, attempt = j.attempt - 1 where j.id = suspend.job
$$;

create or replace function zirbana.step(id uuid, delivery uuid, name text, result jsonb) returns jsonb language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(step.id, step.delivery);
    met zirbana.op := zirbana.recorded(got, 'step', step.name);
begin
    perform zirbana.mark(step.id, got.replayed + 1);
    if met.phase = 'completed' then
        update zirbana.job j set replayed = got.replayed + 1 where j.id = step.id;
        return met.outcome;
    end if;
    perform zirbana.journal(got, 'step', step.name, null, step.result);
    return step.result;
end $$;

create or replace function zirbana.sleep(id uuid, delivery uuid, duration interval) returns boolean language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(sleep.id, sleep.delivery);
    met zirbana.op := zirbana.recorded(got, 'sleep', 'sleep');
    due timestamptz := coalesce(met.deadline, clock_timestamp() + sleep.duration);
begin
    perform zirbana.mark(sleep.id, got.replayed + 1);
    if met.phase = 'completed' then
        update zirbana.job j set replayed = got.replayed + 1 where j.id = sleep.id;
        return true;
    end if;
    if due <= clock_timestamp() then
        perform zirbana.journal(got, 'sleep', 'sleep', due, 'true');
        return true;
    end if;
    perform zirbana.journal(got, 'sleep', 'sleep', due, null);
    perform zirbana.suspend(sleep.id, due);
    return false;
end $$;

create or replace function zirbana.wait(id uuid, delivery uuid, name text, timeout interval) returns jsonb language plpgsql as $$
declare
    owning text := (select j.queue from zirbana.job j where j.id = wait.id);
    got zirbana.job;
    met zirbana.op;
    due timestamptz;
    emitted zirbana.event;
    outcome jsonb;
begin
    if wait.timeout is null then
        raise exception 'wait % of job % states no timeout', wait.name, wait.id using errcode = 'null_value_not_allowed';
    end if;
    perform pg_advisory_xact_lock(hashtextextended(jsonb_build_array(owning, wait.name)::text, 0));
    got := zirbana.hold(wait.id, wait.delivery);
    met := zirbana.recorded(got, 'wait', wait.name);
    perform zirbana.mark(wait.id, got.replayed + 1);
    if met.phase = 'completed' then
        update zirbana.job j set replayed = got.replayed + 1 where j.id = wait.id;
        return met.outcome;
    end if;
    due := coalesce(met.deadline, clock_timestamp() + wait.timeout);
    select * into emitted from zirbana.event e where e.queue = got.queue and e.name = wait.name;
    outcome := case when emitted.name is not null and emitted.at <= due then jsonb_build_object('event', emitted.payload)
                    when due <= clock_timestamp() then to_jsonb('timeout'::text) end;
    perform zirbana.journal(got, 'wait', wait.name, due, outcome);
    if outcome is null then
        perform zirbana.suspend(wait.id, due);
    end if;
    return outcome;
end $$;

create or replace function zirbana.emitted(queue text, name text, payload jsonb) returns int language plpgsql as $$
declare
    woken int;
begin
    perform pg_advisory_xact_lock(hashtextextended(jsonb_build_array(emitted.queue, emitted.name)::text, 0));
    insert into zirbana.event (queue, name, payload) values (emitted.queue, emitted.name, emitted.payload) on conflict do nothing;
    if not found then
        return 0;
    end if;
    update zirbana.job j set visible_at = least(j.visible_at, zirbana.visible(null)) from zirbana.op o
        where o.job = j.id and o.kind = 'wait' and o.phase = 'pending' and o.name = emitted.name
          and j.queue = emitted.queue and j.state = 'waiting' and j.delivery is null;
    get diagnostics woken = row_count;
    if woken > 0 then
        perform zirbana.notify();
    end if;
    return woken;
end $$;

create or replace function zirbana.emit(queue text, name text, payload json) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named zirbana.queue := zirbana.admitted(emit.queue);
    made uuid;
begin
    if named.stream then
        raise exception 'stream % takes no event', emit.queue using errcode = 'ZW003';
    end if;
    if named.receiver is null then
        return zirbana.emitted(emit.queue, emit.name, emit.payload::jsonb);
    end if;
    made := zirbana.operation_id();
    insert into zirbana.outbox (id, queue, message, event, digest)
        values (made, emit.queue, emit.payload, emit.name, zirbana.digest(emit.queue, made, emit.name, null, null, emit.payload, '{}'))
        on conflict do nothing;
    return 0;
end $$;
