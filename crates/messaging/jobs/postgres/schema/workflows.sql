create or replace function jobs.record_step(id uuid, delivery uuid, kind jobs.operation_kind, name text, result jsonb default null, delay interval default null) returns jsonb language plpgsql as $$
#variable_conflict use_column
declare
    got jobs.job;
    met jobs.workflow_step;
    due timestamptz;
    outcome jsonb;
begin
    if record_step.kind = 'wait' then
        perform pg_advisory_xact_lock(hashtextextended(jsonb_build_array(j.queue, record_step.name)::text, 0)) from jobs.job j where j.id = record_step.id;
    end if;
    got := jobs.lock_leased_job(record_step.id, record_step.delivery);
    select * into met from jobs.workflow_step o where o.job = got.id and o.position = got.replayed + 1;
    if found and (met.kind, met.name) <> (record_step.kind, record_step.name) then
        raise exception 'job % meets % %, where its run recorded % %', got.id, record_step.kind, record_step.name, met.kind, met.name using errcode = 'JB004';
    end if;
    perform jobs.set_operation_context(got.id, got.replayed + 1);
    due := coalesce(met.deadline, clock_timestamp() + record_step.delay);
    outcome := coalesce(met.result, case record_step.kind
        when 'step' then record_step.result
        when 'sleep' then case when due <= clock_timestamp() then 'true'::jsonb end
        when 'wait' then coalesce((select jsonb_build_object('signal', s.payload) from jobs.signal s where s.queue = got.queue and s.name = record_step.name and s.sent_at <= due),
                                  case when due <= clock_timestamp() then '"timeout"'::jsonb end) end);
    insert into jobs.workflow_step as o (job, position, kind, name, deadline, result) values (got.id, got.replayed + 1, record_step.kind, record_step.name, due, outcome)
        on conflict (job, position) do update set result = excluded.result where o.result is null and excluded.result is not null;
    update jobs.job j set run_version = coalesce(j.run_version, j.lease_version), replayed = j.replayed + case when outcome is null then 0 else 1 end where j.id = got.id;
    if outcome is null and record_step.kind <> 'step' then
        update jobs.job j set visible_at = greatest(due, jobs.visible_after(null)), delivery = null, lease_until = null, attempt = j.attempt - 1 where j.id = got.id;
        if due < got.visible_at then
            perform jobs.notify_workers(got.queue);
        end if;
    end if;
    return outcome;
end $$;

create or replace function jobs.deliver_signal(queue text, name text, payload jsonb) returns int language plpgsql as $$
declare
    arrived timestamptz;
    woken int;
begin
    perform pg_advisory_xact_lock(hashtextextended(jsonb_build_array(deliver_signal.queue, deliver_signal.name)::text, 0));
    arrived := clock_timestamp();
    insert into jobs.signal (queue, name, payload, sent_at) values (deliver_signal.queue, deliver_signal.name, deliver_signal.payload, arrived) on conflict do nothing;
    if not found then
        return 0;
    end if;
    update jobs.job j set visible_at = jobs.visible_after(null) from jobs.workflow_step o
        where o.job = j.id and o.kind = 'wait' and o.result is null and o.name = deliver_signal.name and o.deadline >= arrived
          and j.queue = deliver_signal.queue and j.state = 'waiting' and j.delivery is null and j.visible_at > arrived;
    get diagnostics woken = row_count;
    if woken > 0 then
        perform jobs.notify_workers(deliver_signal.queue);
    end if;
    return woken;
end $$;

create or replace function jobs.signal(queue text, name text, payload json) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named jobs.queue := jobs.authorize_send(signal.queue);
begin
    if named.stream then
        raise exception 'stream % takes no signal', signal.queue using errcode = 'JB003';
    end if;
    if named.remote_app is null then
        return jobs.deliver_signal(signal.queue, signal.name, signal.payload::jsonb);
    end if;
    perform jobs.enqueue_outbox(jobs.operation_id(), signal.queue, signal.payload, '{}', null, signal.name, null);
    return 0;
end $$;
