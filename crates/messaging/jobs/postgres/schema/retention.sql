-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [EXPIRY]

create function jobs.end_expired(queues text[], most int) returns int begin atomic
    with clock as materialized (select jobs.now() as at), due as (
        select j.id from clock cross join unnest(queues) q (name) cross join lateral (
            select j.id from jobs.job j where j.queue = q.name and j.finished_at is null and j.deadline <= clock.at and not jobs.is_leased(j, clock.at)
            order by j.deadline limit most for update skip locked) j
        limit most
    )
    select coalesce(sum(cardinality(e.ids)), 0) from (select jobs.finish(array_agg(row(d.id, null, 'expired', null)::jobs.settlement)) as ids from due d having count(*) > 0) e;
end;

create function jobs.delete_expired(queues text[], most int) returns int begin atomic
    with clock as materialized (select jobs.now() as at)
    delete from jobs.worker w using clock where w.present_until <= clock.at and (
        exists (select from jobs.worker l where l.queue = w.queue and l.stream_group = w.stream_group and (l.present_until, l.id) > (w.present_until, w.id)
                    and (l.version, l.origin) is not distinct from (w.version, w.origin) and (l.report->>'settled' <> '0' or w.report->>'settled' = '0'))
        or not exists (select from jobs.queue q where q.name = w.queue and w.present_until > clock.at - q.retention)
           and not exists (select from jobs.job j where j.queue = w.queue and j.stream_group = w.stream_group and j.outcome is null and j.run_version = w.version));
    delete from jobs.draining_origin o where o.drained_at < jobs.now() - (select max(q.retention) from jobs.queue q where q.stored)
        and not exists (select from jobs.worker w where w.origin = o.origin);
    with claim as (
        delete from jobs.key_claim c where c.ctid = any(array(
            select c.ctid from jobs.key_claim c where c.expires_at <= jobs.now() and c.queue = any(queues) order by c.expires_at limit most for update skip locked)) returning c.key
    ), finished as (
        delete from jobs.job j where j.ctid = any(array(
            select j.ctid from jobs.queue q cross join lateral (
                select j.ctid from jobs.job j where j.queue = q.name and jobs.is_expired(j, q) order by j.finished_at limit most for update skip locked) j
            where q.name = any(queues) limit most)) returning j.id
    ), due as (
        select s.queue, s.name, s.sent_at from jobs.signal s where s.expires_at < jobs.now() and s.queue = any(queues) order by s.expires_at limit most for update skip locked
    ), oldest as materialized (
        select q.name as queue, q.retention, least((select min(j.enqueued_at) from jobs.job j where j.queue = q.name and j.finished_at is null),
                                                   (select min(j.enqueued_at) from jobs.job j where j.queue = q.name and j.outcome >= 'failed' and not jobs.is_expired(j, q))) as enqueued_at
        from jobs.queue q where q.name in (select d.queue from due d)
    ), signal as (
        merge into jobs.signal s using (select d.queue, d.name, o.retention, o.enqueued_at <= d.sent_at + o.retention as is_needed from due d join oldest o on o.queue = d.queue) d
            on (s.queue, s.name) = (d.queue, d.name)
            when matched and d.is_needed then update set expires_at = jobs.now() + d.retention
            when matched then delete returning s.name
    ), message as (
        delete from jobs.outbox o where o.ctid = any(array(
            select o.ctid from jobs.installation i cross join jobs.queue q cross join lateral (
                select o.ctid from jobs.outbox o where o.queue = q.name and o.refusal is null and q.retention is not null
                    and o.settled_at < least(statement_timestamp() - q.retention, i.recoverable_since, (
                        select l.settled_at from jobs.outbox l where l.queue = q.name and l.accepted_position >= jobs.microseconds(q.recoverable_since - timestamptz 'epoch')
                        order by l.accepted_position limit 1))
                order by o.settled_at limit most for update skip locked) o
            where q.name = any(queues) limit most)) returning o.id, o.queue, o.position, o.accepted_position
    ), receipt as (
        delete from jobs.inbox r using message m, jobs.installation i where r.id = m.id and r.origin = i.origin
    ), pruned as (
        update jobs.queue q set pruned_through = greatest(q.pruned_through, m.position), pruned_accepted_position = greatest(q.pruned_accepted_position, m.accepted_position)
            from (select m.queue, max(m.position) as position, max(m.accepted_position) as accepted_position from message m group by m.queue) m where q.name = m.queue
    )
    select greatest((select count(*) from claim), (select count(*) from finished), (select count(*) from signal), (select count(*) from message));
end;

create function jobs.expire_records(queues text[], most int) returns int begin atomic
    with expiring as materialized (
        select t.stream, t.position, jobs.first_kept(h, q.retention, h.max_bytes, most) as kept
        from jobs.queue q join jobs.stream h on h.stream = q.name join jobs.stream_start t on t.stream = h.stream where q.stored and q.name = any(queues) for update of t skip locked
    ), gone as (
        delete from jobs.stream_record r using expiring e where r.stream = e.stream and r.position >= e.position and r.position < e.kept returning r.stream, r.position, r.stored_at
    ), passed as (
        update jobs.stream_start t set position = g.position + 1, stored_at = g.stored_at
            from (select g.stream, max(g.position) as position, max(g.stored_at) as stored_at from gone g group by g.stream) g where t.stream = g.stream
    )
    select coalesce(max(g.count), 0) from (select count(*) from gone g group by g.stream) g;
end;

-- --- [MAINTENANCE]

create function jobs.advance_visibility_floor(queues text[]) returns void language plpgsql as $$
declare
    clock constant timestamptz := clock_timestamp();
    held constant jobs.installation := (select i from jobs.installation i);
    ahead constant interval := greatest(held.clock_offset, jobs.duration(held.clock_read_at - clock)::interval);
    is_reset constant boolean := ahead > held.clock_offset;
    writers text[];
    is_held boolean;
begin
    select array_agg(distinct l.virtualtransaction) filter (where is_reset
               or l.relation = any(array['jobs.job', 'jobs.stream_buffer']::regclass[]) and d.datname = current_database() and l.mode in ('RowShareLock', 'RowExclusiveLock')),
           not is_reset and (coalesce(bool_or(l.virtualtransaction = any(held.floor_writers)), false) or current_setting('transaction_isolation') <> 'read committed')
        into writers, is_held from pg_locks l left join pg_database d on d.oid = l.database;
    update jobs.installation set clock_offset = ahead, clock_read_at = clock + ahead, floor_sampled_at = case when is_held then floor_sampled_at else clock + ahead end,
                                 floor_writers = case when is_held then floor_writers else writers end;
    update jobs.queue set visible_from = '-infinity', buffered_from = '-infinity' where is_reset;
    update jobs.queue q set visible_from = greatest(q.visible_from, f.visible_at), buffered_from = greatest(q.buffered_from, f.buffered_at)
        from (select f.name, least(held.floor_sampled_at, (
                  select min(j.visible_at) from (select '' as name union all select g.name from jobs.consumer_group g where g.stream = f.name) reader cross join lateral (
                      select j.visible_at from jobs.job j where j.queue = f.name and j.stream_group = reader.name and j.finished_at is null and j.visible_at >= f.visible_from
                      order by j.visible_at limit 1) j)) as visible_at,
                     least(held.floor_sampled_at, (
                         select b.buffered_at from jobs.stream_buffer b where b.stream = f.name and b.buffered_at >= f.buffered_from order by b.buffered_at limit 1)) as buffered_at
              from jobs.queue f where f.name = any(queues)) f
        where not is_reset and not is_held and held.floor_sampled_at is not null and q.name = f.name and (q.visible_from < f.visible_at or q.buffered_from < f.buffered_at);
end $$;

create function jobs.maintain() returns interval language plpgsql security definer
    set search_path = pg_catalog, pg_temp set lock_timeout = '1s' set enable_seqscan = off set enable_bitmapscan = off as $$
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
    most := greatest(jobs.end_expired(queues, batch), jobs.delete_expired(queues, batch), jobs.expire_records(queues, batch * 10));
    appended := (select sum(jobs.append_records(h.stream)) from jobs.stream h where h.stream = any(queues));
    return case when most >= batch or appended > 0 and exists (select from jobs.stream h where jobs.has_buffered(h.stream)) then interval '0'
                when exists (select from jobs.queue q cross join lateral (
                    select from jobs.job j where j.queue = q.name and not jobs.is_unresolved(j) and j.finished_at > statement_timestamp() - idle limit 1) j)
                  or exists (select from jobs.stream h where h.stream = any(queues) and jobs.stored_before(h.stream, h.next_position) > statement_timestamp() - idle) then interval '1 second'
                else idle end;
end $$;
