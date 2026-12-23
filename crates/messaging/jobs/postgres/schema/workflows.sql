create or replace function jobs.find_step(got jobs.job, kind jobs.operation_kind, name text) returns jobs.workflow_step language plpgsql stable as $$
declare
    met jobs.workflow_step;
begin
    select * into met from jobs.workflow_step o where o.job = got.id and o.position = got.replayed + 1;
    if found and (met.kind <> find_step.kind or met.name <> find_step.name) then
        raise exception 'job % meets % %, where its run recorded % %', got.id, find_step.kind, find_step.name, met.kind, met.name
            using errcode = 'JB004',
                  detail = jsonb_build_object('recorded', jsonb_build_object('kind', met.kind, 'name', met.name),
                                              'met', jsonb_build_object('kind', find_step.kind, 'name', find_step.name))::text;
    end if;
    return met;
end $$;

create or replace function jobs.record_step(got jobs.job, kind jobs.operation_kind, name text, deadline timestamptz, result jsonb) returns void language sql as $$
    insert into jobs.workflow_step (job, position, kind, name, status, deadline, result)
        values (record_step.got.id, record_step.got.replayed + 1, record_step.kind, record_step.name, case when record_step.result is null then 'pending' else 'completed' end::jobs.step_status,
                record_step.deadline, record_step.result)
        on conflict (job, position) do update set status = excluded.status, result = excluded.result;
    update jobs.job j set run_version = j.lease_version where j.id = record_step.got.id and j.run_version is null;
    update jobs.job j set replayed = j.replayed + 1 where j.id = record_step.got.id and record_step.result is not null;
$$;

create or replace function jobs.suspend_workflow(job uuid, due timestamptz) returns void language sql as $$
    update jobs.job j set visible_at = greatest(suspend_workflow.due, jobs.visible_after(null)), delivery = null, lease_until = null, attempt = j.attempt - 1 where j.id = suspend_workflow.job
$$;

create or replace function jobs.step(id uuid, delivery uuid, name text, result jsonb) returns jsonb language plpgsql as $$
declare
    got jobs.job := jobs.lock_leased_job(step.id, step.delivery);
    met jobs.workflow_step := jobs.find_step(got, 'step', step.name);
begin
    perform jobs.set_operation_context(step.id, got.replayed + 1);
    if met.status = 'completed' then
        update jobs.job j set replayed = got.replayed + 1 where j.id = step.id;
        return met.result;
    end if;
    perform jobs.record_step(got, 'step', step.name, null, step.result);
    return step.result;
end $$;

create or replace function jobs.sleep(id uuid, delivery uuid, duration interval) returns boolean language plpgsql as $$
declare
    got jobs.job := jobs.lock_leased_job(sleep.id, sleep.delivery);
    met jobs.workflow_step := jobs.find_step(got, 'sleep', 'sleep');
    due timestamptz := coalesce(met.deadline, clock_timestamp() + sleep.duration);
begin
    perform jobs.set_operation_context(sleep.id, got.replayed + 1);
    if met.status = 'completed' then
        update jobs.job j set replayed = got.replayed + 1 where j.id = sleep.id;
        return true;
    end if;
    if due <= clock_timestamp() then
        perform jobs.record_step(got, 'sleep', 'sleep', due, 'true');
        return true;
    end if;
    perform jobs.record_step(got, 'sleep', 'sleep', due, null);
    perform jobs.suspend_workflow(sleep.id, due);
    return false;
end $$;

create or replace function jobs.wait(id uuid, delivery uuid, name text, timeout interval) returns jsonb language plpgsql as $$
declare
    queue_name text := (select j.queue from jobs.job j where j.id = wait.id);
    got jobs.job;
    met jobs.workflow_step;
    due timestamptz;
    received jobs.signal;
    outcome jsonb;
begin
    if wait.timeout is null then
        raise exception 'wait % of job % states no timeout', wait.name, wait.id using errcode = 'null_value_not_allowed';
    end if;
    perform pg_advisory_xact_lock(hashtextextended(jsonb_build_array(queue_name, wait.name)::text, 0));
    got := jobs.lock_leased_job(wait.id, wait.delivery);
    met := jobs.find_step(got, 'wait', wait.name);
    perform jobs.set_operation_context(wait.id, got.replayed + 1);
    if met.status = 'completed' then
        update jobs.job j set replayed = got.replayed + 1 where j.id = wait.id;
        return met.result;
    end if;
    due := coalesce(met.deadline, clock_timestamp() + wait.timeout);
    select * into received from jobs.signal s where s.queue = got.queue and s.name = wait.name;
    outcome := case when received.name is not null and received.sent_at <= due then jsonb_build_object('signal', received.payload)
                    when due <= clock_timestamp() then to_jsonb('timeout'::text) end;
    perform jobs.record_step(got, 'wait', wait.name, due, outcome);
    if outcome is null then
        perform jobs.suspend_workflow(wait.id, due);
    end if;
    return outcome;
end $$;

create or replace function jobs.deliver_signal(queue text, name text, payload jsonb) returns int language plpgsql as $$
declare
    woken int;
begin
    perform pg_advisory_xact_lock(hashtextextended(jsonb_build_array(deliver_signal.queue, deliver_signal.name)::text, 0));
    insert into jobs.signal (queue, name, payload) values (deliver_signal.queue, deliver_signal.name, deliver_signal.payload) on conflict do nothing;
    if not found then
        return 0;
    end if;
    update jobs.job j set visible_at = least(j.visible_at, jobs.visible_after(null)) from jobs.workflow_step o
        where o.job = j.id and o.kind = 'wait' and o.status = 'pending' and o.name = deliver_signal.name
          and j.queue = deliver_signal.queue and j.state = 'waiting' and j.delivery is null;
    get diagnostics woken = row_count;
    if woken > 0 then
        perform jobs.notify_workers(deliver_signal.queue);
    end if;
    return woken;
end $$;

create or replace function jobs.signal(queue text, name text, payload json) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named jobs.queue := jobs.authorize_send(signal.queue);
    operation uuid;
begin
    if named.stream then
        raise exception 'stream % takes no signal', signal.queue using errcode = 'JB003';
    end if;
    if named.remote_app is null then
        return jobs.deliver_signal(signal.queue, signal.name, signal.payload::jsonb);
    end if;
    operation := jobs.operation_id();
    insert into jobs.outbox (id, queue, message, signal, digest)
        values (operation, signal.queue, signal.payload, signal.name, jobs.digest(signal.queue, operation, signal.name, null, null, signal.payload, '{}'))
        on conflict do nothing;
    perform jobs.notify_relay(signal.queue);
    return 0;
end $$;
