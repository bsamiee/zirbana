create or replace function jobs.open_operation(id uuid, delivery uuid) returns void language plpgsql as $$
begin
    perform jobs.set_operation_context(j.id, j.replayed + 1) from jobs.job j where j.id = open_operation.id and j.delivery = open_operation.delivery;
    if not found then
        raise exception 'delivery % of job % no longer holds its lease', open_operation.delivery, open_operation.id using errcode = 'JB001';
    end if;
end $$;

create or replace function jobs.signal_lock(queue text, name text) returns bigint language sql stable as $$
    select hashtextextended(jsonb_build_array('jobs.signal', signal_lock.queue, signal_lock.name)::text, 0)
$$;

create or replace function jobs.record_step(id uuid, delivery uuid, kind jobs.operation_kind, name text, result jsonb default null, delay interval default null, step bigint default null) returns jsonb
    language plpgsql set lock_timeout = '1s' as $$
declare
    got jobs.job := (select j from jobs.job j where j.id = record_step.id for update);
    place int := coalesce(record_step.step, got.replayed + 1);
    met jobs.workflow_step;
    clock timestamptz := jobs.now();
    due timestamptz;
    undecided boolean;
    reading jsonb;
begin
    if (got.delivery = record_step.delivery) is not true then
        if record_step.kind <> 'step' and got.settled = record_step.delivery and got.finished_at is null then
            return null;
        end if;
        perform jobs.lock_leased_job(record_step.id, record_step.delivery);
    end if;
    select * into met from jobs.workflow_step o where o.job = got.id and o.position = place;
    if (met.kind, met.name) <> (record_step.kind, record_step.name) then
        raise exception 'job % meets % %, where its run recorded % %', got.id, record_step.kind, record_step.name, met.kind, met.name using errcode = 'JB004';
    end if;
    perform jobs.set_operation_context(got.id, place);
    due := coalesce(met.deadline, clock + record_step.delay);
    undecided := record_step.kind = 'wait' and not pg_try_advisory_xact_lock_shared(jobs.signal_lock(got.queue, record_step.name));
    reading := coalesce(met.result, case record_step.kind
        when 'step' then record_step.result
        when 'sleep' then case when due <= clock then 'true'::jsonb end
        when 'wait' then coalesce((select jsonb_build_object('signal', s.payload) from jobs.signal s where s.queue = got.queue and s.name = record_step.name and s.sent_at <= due),
                                  case when due <= clock and not undecided then '"timeout"'::jsonb end) end);
    insert into jobs.workflow_step as o (job, position, kind, name, deadline, result) values (got.id, place, record_step.kind, record_step.name, due, reading)
        on conflict (job, position) do update set result = excluded.result where o.result is null and excluded.result is not null;
    got.run_version := case when met.position is null then got.lease_version else got.run_version end;
    if reading is not null or record_step.kind = 'step' then
        got.replayed := case when reading is null then got.replayed else greatest(got.replayed, place) end;
        update jobs.job j set run_version = got.run_version, replayed = got.replayed where j.id = got.id and (j.run_version, j.replayed) is distinct from (got.run_version, got.replayed);
    else
        update jobs.job j set run_version = got.run_version, attempt = j.attempt - 1, settled = j.delivery, delivery = null,
                              visible_at = case when undecided then jobs.now() + interval '1 second' else greatest(due, jobs.now()) end
            where j.id = got.id returning j.visible_at into due;
        perform jobs.notify_workers(got.queue) where due < got.visible_at;
    end if;
    return reading;
end $$;

create or replace function jobs.deliver_signal(queue text, name text, payload jsonb) returns int language sql as $$
    select pg_advisory_xact_lock(jobs.signal_lock(deliver_signal.queue, deliver_signal.name));
    with delivered as (
        insert into jobs.signal (queue, name, payload, sent_at, expires_at)
            select q.name, deliver_signal.name, deliver_signal.payload, clock.at, clock.at + q.retention
            from jobs.queue q cross join (select jobs.now() as at) clock where q.name = deliver_signal.queue
            on conflict do nothing returning queue, name, sent_at
    ), woken as (
        update jobs.job j set visible_at = jobs.now() from delivered d join jobs.workflow_step o on o.name = d.name and o.kind = 'wait' and o.result is null and o.deadline >= d.sent_at
            where j.id = o.job and j.queue = d.queue and j.finished_at is null and j.delivery is null and j.visible_at > d.sent_at returning j.queue
    )
    select count(*)::int from (select jobs.notify_workers(w.queue) from woken w) notified
$$;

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
