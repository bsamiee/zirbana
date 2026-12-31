create or replace function jobs.advance_visibility_floor(queues text[]) returns void language plpgsql as $$
declare
    clock constant timestamptz := clock_timestamp();
    held jobs.installation;
    ahead interval;
    writers text[];
    is_held boolean;
begin
    select * into held from jobs.installation;
    ahead := greatest(held.clock_offset, jobs.duration(held.clock_read_at - clock)::interval);
    select array_agg(distinct l.virtualtransaction) filter (where ahead > held.clock_offset
               or l.relation = any(array['jobs.job', 'jobs.stream_buffer']::regclass[]) and d.datname = current_database() and l.mode in ('RowShareLock', 'RowExclusiveLock')),
           coalesce(bool_or(l.virtualtransaction = any(held.floor_writers)), false) or current_setting('transaction_isolation') <> 'read committed'
        into writers, is_held from pg_locks l left join pg_database d on d.oid = l.database;
    if ahead > held.clock_offset then
        update jobs.queue set visible_from = '-infinity', buffered_from = '-infinity';
    elsif is_held then
        update jobs.installation set clock_read_at = clock + ahead;
        return;
    else
        update jobs.queue q set visible_from = greatest(q.visible_from, f.at), buffered_from = greatest(q.buffered_from, f.buffered)
            from (select f.name, least(held.floor_sampled_at, (
                      select min(w.visible_at) from (select '' as name union all select g.name from jobs.consumer_group g where g.stream = f.name) reader cross join lateral (
                          select j.visible_at from jobs.job j where j.queue = f.name and j.stream_group = reader.name and j.finished_at is null and j.visible_at >= f.visible_from
                          order by j.visible_at limit 1) w)) as at,
                         least(held.floor_sampled_at, (select b.buffered_at from jobs.stream_buffer b where b.stream = f.name and b.buffered_at >= f.buffered_from order by b.buffered_at limit 1)) as buffered
                  from jobs.queue f where f.name = any(advance_visibility_floor.queues)) f
            where held.floor_sampled_at is not null and q.name = f.name and (q.visible_from < f.at or q.buffered_from < f.buffered);
    end if;
    update jobs.installation set clock_offset = ahead, clock_read_at = clock + ahead, floor_sampled_at = clock + ahead, floor_writers = writers;
end $$;

create or replace function jobs.end_expired(queues text[], most int) returns int language sql as $$
    with clock as materialized (select jobs.now() as at),
         due as (select j.id from clock cross join unnest(end_expired.queues) q (name) cross join lateral (
                     select j.id from jobs.job j where j.queue = q.name and j.finished_at is null and j.deadline <= clock.at and not jobs.is_leased(j, clock.at)
                     order by j.deadline limit end_expired.most for update skip locked) j limit end_expired.most),
         ended as (select jobs.finish(array_agg(d.id), array_agg('expired'::jobs.job_outcome), null, true) as ids from due d having count(*) > 0)
    select coalesce(sum(cardinality(e.ids)), 0)::int from ended e
$$;

create or replace function jobs.delete_expired(queues text[], most int) returns int language sql as $$
    with clock as materialized (select jobs.now() as at)
    delete from jobs.worker w using clock where w.present_until <= clock.at and (
        exists (select from jobs.worker l where l.queue = w.queue and l.stream_group = w.stream_group and (l.present_until, l.id) > (w.present_until, w.id)
                    and (l.version, l.process, l.release) is not distinct from (w.version, w.process, w.release) and (l.settled > 0 or w.settled = 0))
        or not exists (select from jobs.queue q where q.name = w.queue and w.present_until > clock.at - q.retention)
           and not exists (select from jobs.job j where j.queue = w.queue and j.stream_group = w.stream_group and j.finished_at is null and j.run_version = w.version));
    delete from jobs.draining_origin o where o.drained_at < jobs.now() - (select max(q.retention) from jobs.queue q where q.stored)
        and not exists (select from jobs.worker w where (w.process, w.release) = (o.process, o.release));
    with clock as materialized (select jobs.now() as at), claim as (
        delete from jobs.key_claim c using (
            select c.queue, c.key from jobs.key_claim c where c.expires_at <= (select clock.at from clock) and c.queue = any(queues) order by c.expires_at limit most for update of c skip locked) d
            where (c.queue, c.key) = (d.queue, d.key) returning c.key
    ), finished as (
        delete from jobs.job j where j.id = any(array(
            select e.id from jobs.queue q cross join lateral (
                select e.id from jobs.job e where e.queue = q.name and jobs.is_expired(e, q) order by e.finished_at limit most for update skip locked) e where q.name = any(queues) limit most)) returning j.id
    ), due as (
        select s.queue, s.name, s.sent_at from jobs.signal s where s.expires_at < (select clock.at from clock) and s.queue = any(queues) order by s.expires_at limit most for update of s skip locked
    ), oldest as materialized (
        select q.name as queue, q.retention, least((select min(j.enqueued_at) from jobs.job j where j.queue = q.name and j.finished_at is null),
                                                   (select min(j.enqueued_at) from jobs.job j where j.queue = q.name and j.outcome >= 'failed' and not jobs.is_expired(j, q))) as enqueued_at
        from jobs.queue q where q.name in (select d.queue from due d)
    ), signal as (
        merge into jobs.signal s using (select d.queue, d.name, clock.at + o.retention as renewed_at, o.enqueued_at <= d.sent_at + o.retention as is_needed from clock cross join due d join oldest o on o.queue = d.queue) d
            on (s.queue, s.name) = (d.queue, d.name)
            when matched and d.is_needed then update set expires_at = d.renewed_at
            when matched then delete returning s.name
    ), message as (
        delete from jobs.outbox o using (
            select o.id from jobs.installation i cross join jobs.queue q cross join lateral (
                select o.id from jobs.outbox o where o.queue = q.name
                    and q.retention is not null and o.acknowledged_at < least(statement_timestamp() - q.retention, i.recoverable_since, (
                        select l.acknowledged_at from jobs.outbox l where l.queue = q.name and l.accepted_position >= jobs.microseconds(q.recoverable_since - timestamptz 'epoch') order by l.accepted_position limit 1))
                order by o.acknowledged_at limit most for update skip locked) o where q.name = any(queues) limit most) d
            where o.id = d.id returning o.id, o.queue, o.position, o.accepted_position
    ), receipt as (
        delete from jobs.inbox r using message m, jobs.installation i where r.id = m.id and r.origin = i.origin
    ), pruned as (
        update jobs.queue q set pruned_through = greatest(q.pruned_through, g.position), pruned_accepted_position = greatest(q.pruned_accepted_position, g.accepted)
            from (select queue, max(position) as position, max(accepted_position) as accepted from message group by queue) g where q.name = g.queue
    )
    select greatest((select count(*) from claim), (select count(*) from finished), (select count(*) from signal), (select count(*) from message))::int
$$;

create or replace function jobs.expire_records(named jobs.queue, most int) returns int language plpgsql set plan_cache_mode = force_custom_plan as $$
declare
    start jobs.stream_start;
    held jobs.stream;
    kept bigint;
    deleted int;
begin
    select t.* into start from jobs.stream_start t where t.stream = named.name for update skip locked;
    select h.* into held from jobs.stream h where h.name = start.stream;
    kept := least(start.position + most, held.next_position);
    kept := coalesce((select o.position from (select r.position, r.sent_at, start.bytes + sum(r.bytes) over (order by r.position) as gone
                                              from jobs.stream_record r where r.stream = start.stream and r.position >= start.position and r.position < kept) o
                      where o.sent_at >= statement_timestamp() - named.retention and (held.stored_bytes - o.gone >= held.max_bytes) is not true order by o.position limit 1), kept);
    with gone as (delete from jobs.stream_record r where r.stream = start.stream and r.position >= start.position and r.position < kept returning r.stored_at, r.bytes)
    update jobs.stream_start t set position = kept, stored_at = g.stored_at, bytes = t.bytes + g.bytes from (select count(*), max(g.stored_at) as stored_at, sum(g.bytes) as bytes from gone g) g
        where t.stream = start.stream and g.count > 0 returning g.count into deleted;
    return coalesce(deleted, 0);
end $$;

create or replace function jobs.maintain() returns interval language plpgsql security definer set search_path = pg_catalog, pg_temp set lock_timeout = '1s' set enable_seqscan = off set enable_bitmapscan = off as $$
declare
    idle constant interval := '30 seconds';
    batch constant int := 1000;
    queues text[];
    most int;
    appended int;
begin
    if not pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) then
        return idle;
    end if;
    queues := array(select q.name from jobs.queue q where q.stage in ('sending', 'serving') order by q.name for no key update skip locked);
    perform jobs.advance_visibility_floor(queues);
    most := greatest(jobs.end_expired(queues, batch), jobs.delete_expired(queues, batch), (select max(jobs.expire_records(q, batch * 10)) from jobs.queue q where q.stored and q.stream and q.name = any(queues)));
    appended := (select sum(jobs.append_records(h.name)) from jobs.stream h where h.name = any(queues));
    return case when most >= batch or appended > 0 and exists (select from jobs.queue q join jobs.stream_buffer b on b.stream = q.name and b.buffered_at >= q.buffered_from) then interval '0'
                when exists (select from jobs.queue q cross join lateral (
                    select from jobs.job j where j.queue = q.name and not jobs.is_unresolved(j) and j.finished_at > statement_timestamp() - idle limit 1) j)
                  or exists (select from jobs.stream h where h.name = any(queues) and jobs.stored_before(h.name, h.next_position) > statement_timestamp() - idle) then interval '1 second'
                else idle end;
end $$;
