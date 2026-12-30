create or replace function jobs.signal_lock(queue text, name text) returns bigint language sql stable as $$
    select hashtextextended(jsonb_build_array('jobs.signal', signal_lock.queue, signal_lock.name)::text, 0)
$$;

create or replace function jobs.record_step(id uuid, delivery uuid, step_id uuid, kind jobs.operation_kind, name text, parent uuid,
                                            result jsonb, delay interval, receipt text)
    returns table (recorded jsonb, was_pending boolean, known_receipt text) language plpgsql set lock_timeout = '1s' as $$
declare
    got record;
    met jobs.workflow_step;
    clock timestamptz := jobs.now();
    due timestamptz;
    undecided boolean;
    suspends constant boolean := record_step.kind in ('sleep', 'wait');
begin
    select j.queue, j.settled, j.visible_at, j.finished_at, j.ordering_key into got from jobs.job j where j.id = record_step.id for update;
    if suspends and got.settled = record_step.delivery and got.finished_at is null then
        return next;
        return;
    end if;
    perform jobs.open_operation(record_step.id, record_step.delivery);
    if record_step.parent is not null and not exists (
        select from jobs.workflow_step p where p.job = record_step.id and p.step = record_step.parent and p.delivery = record_step.delivery
            and p.kind = 'step' and p.result is null
    ) then
        raise exception 'job % has no open parent for step %', record_step.id, record_step.name using errcode = 'JB004';
    end if;
    select o.* into met from jobs.workflow_step o where o.job = record_step.id and o.step = record_step.step_id;
    if met.kind <> record_step.kind
        or met.job is null and not suspends and exists (
            select from jobs.pending_effects(record_step.id) p where p.name = record_step.name and p.delivery <> record_step.delivery
        )
        or met.result is null and record_step.result is not null and jobs.unread_steps(record_step.id, record_step.delivery, record_step.step_id) then
        raise exception 'job % cannot resume step % with this workflow', record_step.id, record_step.name using errcode = 'JB004';
    end if;
    due := coalesce(met.deadline, clock + record_step.delay);
    undecided := record_step.kind = 'wait' and not pg_try_advisory_xact_lock_shared(jobs.signal_lock(got.queue, record_step.name));
    recorded := coalesce(met.result, case record_step.kind
        when 'sleep' then case when due <= clock then 'true'::jsonb end
        when 'wait' then coalesce((select jsonb_build_object('signal', s.payload) from jobs.signal s where s.queue = got.queue and s.name = record_step.name and s.sent_at <= due),
                                  case when due <= clock and not undecided then '"timeout"'::jsonb end)
        else record_step.result end);
    was_pending := met.job is not null;
    known_receipt := coalesce(case when met.result is null then record_step.receipt end, met.receipt);
    if met.job is null then
        insert into jobs.workflow_step (job, step, parent, kind, name, delivery, deadline, result, receipt)
            values (record_step.id, record_step.step_id, record_step.parent, record_step.kind, record_step.name, record_step.delivery, due, recorded, known_receipt);
        update jobs.job j set run_version = j.lease_version where j.id = record_step.id and not j.routed and j.run_version is distinct from j.lease_version;
    elsif met.delivery <> record_step.delivery or met.result is null and (recorded is not null or met.receipt is distinct from known_receipt) then
        update jobs.workflow_step o set delivery = record_step.delivery, result = recorded, receipt = known_receipt
            where o.job = record_step.id and o.step = record_step.step_id;
    end if;
    if recorded is null and suspends then
        update jobs.job j set attempt = j.attempt - 1, settled = j.delivery, delivery = null, suspended = true, visible_at = jobs.visibility(case when undecided then jobs.now() + interval '1 second' else due end, j.deadline)
            where j.id = record_step.id returning j.visible_at into due;
        perform jobs.notify_workers(got.queue) where due < got.visible_at or got.ordering_key is not null;
    end if;
    return next;
end $$;

create or replace function jobs.finish_step(id uuid, delivery uuid, step_id uuid, result jsonb) returns jsonb language plpgsql as $$
declare
    recorded jsonb := coalesce(finish_step.result, 'null'::jsonb);
begin
    perform from jobs.job j where j.id = finish_step.id for update;
    perform jobs.open_operation(finish_step.id, finish_step.delivery);
    if jobs.unread_steps(finish_step.id, finish_step.delivery, finish_step.step_id) then
        raise exception 'delivery % did not read all children of step %', finish_step.delivery, finish_step.step_id using errcode = 'JB004';
    end if;
    update jobs.workflow_step o set result = recorded
        where o.job = finish_step.id and o.delivery = finish_step.delivery and o.step = finish_step.step_id
          and o.kind = 'step' and o.result is null;
    if not found then
        raise exception 'delivery % no longer owns unrecorded step %', finish_step.delivery, finish_step.step_id using errcode = 'JB004';
    end if;
    return recorded;
end $$;

create or replace function jobs.unread_steps(id uuid, delivery uuid, parent uuid) returns boolean language sql stable as $$
    select exists (select from jobs.workflow_step o where o.job = unread_steps.id and coalesce(o.parent, o.job) = coalesce(unread_steps.parent, unread_steps.id)
        and (o.delivery <> unread_steps.delivery or o.result is null))
$$;

create or replace function jobs.deliver_signal(queue text, name text, payload jsonb, transit interval default '0') returns int language sql as $$
    select pg_advisory_xact_lock(jobs.signal_lock(deliver_signal.queue, deliver_signal.name));
    with delivered as (
        insert into jobs.signal (queue, name, payload, sent_at, expires_at)
            select q.name, deliver_signal.name, deliver_signal.payload, sent.at, sent.at + q.retention
            from jobs.queue q cross join (select jobs.now() - deliver_signal.transit as at) sent where q.name = deliver_signal.queue
            on conflict do nothing returning queue, name, sent_at
    ), waiting as (
        select j.id from delivered d join jobs.workflow_step o on o.name = d.name and o.kind = 'wait' and o.result is null and o.deadline >= d.sent_at join jobs.job j on j.id = o.job
            where j.queue = d.queue and j.finished_at is null and j.delivery is null and j.visible_at > d.sent_at order by j.id for update of j
    ), woken as (
        update jobs.job j set visible_at = jobs.now() from waiting w where j.id = w.id returning jobs.notify_workers(j.queue)
    )
    select count(*)::int from woken
$$;

create or replace function jobs.signal(queue text, name text, payload json) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named jobs.queue := jobs.authorize_send(signal.queue);
begin
    if named.stream then
        raise exception 'stream % takes no signal', signal.queue using errcode = 'JB003';
    end if;
    if named.stored then
        return jobs.deliver_signal(signal.queue, signal.name, signal.payload::jsonb);
    end if;
    insert into jobs.outbox (id, queue, message, signal, digest)
        select n.id, signal.queue, signal.payload, signal.name, jobs.digest(signal.queue, n.id, signal.name, null, null, signal.payload, '{}') from (select uuidv7() as id) n;
    perform jobs.notify_relay(signal.queue);
    return 0;
end $$;
