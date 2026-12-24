create or replace function jobs.signal_lock(queue text, name text) returns bigint language sql stable as $$
    select hashtextextended(jsonb_build_array('jobs.signal', signal_lock.queue, signal_lock.name)::text, 0)
$$;

create or replace function jobs.record_step(id uuid, delivery uuid, kind jobs.operation_kind, name text, result jsonb default null, delay interval default null, step bigint default null) returns jsonb
    language plpgsql set lock_timeout = '1s' as $$
#variable_conflict use_column
declare
    got jobs.job := jobs.lock_leased_job(record_step.id, record_step.delivery);
    place int := coalesce(record_step.step, got.replayed + 1);
    met jobs.workflow_step;
    due timestamptz;
    undecided boolean := record_step.kind = 'wait' and not pg_try_advisory_xact_lock_shared(jobs.signal_lock(got.queue, record_step.name));
    reading jsonb;
begin
    select * into met from jobs.workflow_step o where o.job = got.id and o.position = place;
    if (met.kind, met.name) <> (record_step.kind, record_step.name) then
        raise exception 'job % meets % %, where its run recorded % %', got.id, record_step.kind, record_step.name, met.kind, met.name using errcode = 'JB004';
    end if;
    perform jobs.set_operation_context(got.id, place);
    due := coalesce(met.deadline, jobs.now() + record_step.delay);
    reading := coalesce(met.result, case record_step.kind
        when 'step' then record_step.result
        when 'sleep' then case when due <= jobs.now() then 'true'::jsonb end
        when 'wait' then coalesce((select jsonb_build_object('signal', s.payload) from jobs.signal s where s.queue = got.queue and s.name = record_step.name and s.sent_at <= due),
                                  case when due <= jobs.now() and not undecided then '"timeout"'::jsonb end) end);
    insert into jobs.workflow_step as o (job, position, kind, name, deadline, result) values (got.id, place, record_step.kind, record_step.name, due, reading)
        on conflict (job, position) do update set result = excluded.result where o.result is null and excluded.result is not null;
    if reading is not null or record_step.kind = 'step' then
        update jobs.job j set run_version = coalesce(j.run_version, j.lease_version), replayed = case when reading is null then j.replayed else greatest(j.replayed, place) end where j.id = got.id;
    else
        due := case when undecided then jobs.now() + interval '1 second' else greatest(due, jobs.now()) end;
        update jobs.job j set run_version = coalesce(j.run_version, j.lease_version), attempt = j.attempt - 1, settled = j.delivery, delivery = null, visible_at = due where j.id = got.id;
        if due < got.visible_at then
            perform jobs.notify_workers(got.queue);
        end if;
    end if;
    return reading;
end $$;

create or replace function jobs.deliver_signal(queue text, name text, payload jsonb) returns int language plpgsql as $$
declare
    arrived timestamptz;
    woken int := 0;
begin
    perform pg_advisory_xact_lock(jobs.signal_lock(deliver_signal.queue, deliver_signal.name));
    arrived := jobs.now();
    insert into jobs.signal (queue, name, payload, sent_at, expires_at)
        select q.name, deliver_signal.name, deliver_signal.payload, arrived, arrived + q.retention from jobs.queue q where q.name = deliver_signal.queue on conflict do nothing;
    if found then
        update jobs.job j set visible_at = jobs.now() from jobs.workflow_step o
            where o.job = j.id and o.kind = 'wait' and o.result is null and o.name = deliver_signal.name and o.deadline >= arrived
              and j.queue = deliver_signal.queue and j.finished_at is null and j.delivery is null and j.visible_at > arrived;
        get diagnostics woken = row_count;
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
