create or replace function jobs.advance_visibility_floor() returns void language plpgsql as $$
declare
    clock constant timestamptz := clock_timestamp();
    held jobs.installation;
    ahead interval;
    writers text[];
    is_held boolean;
begin
    select * into held from jobs.installation;
    ahead := greatest(held.clock_offset, held.clock_read_at - clock);
    select array_agg(distinct l.virtualtransaction) filter (where ahead > held.clock_offset or (l.relation, l.mode, d.datname) = ('jobs.job'::regclass, 'RowExclusiveLock', current_database())),
           coalesce(bool_or(l.virtualtransaction = any(held.floor_writers)), false) or current_setting('transaction_isolation') <> 'read committed'
        into writers, is_held from pg_locks l left join pg_database d on d.oid = l.database;
    if ahead > held.clock_offset then
        update jobs.queue set visible_from = '-infinity';
    elsif is_held then
        update jobs.installation set clock_read_at = clock + ahead;
        return;
    else
        update jobs.queue q set visible_from = f.at
            from (select f.name, least(held.floor_sampled_at, (
                      select min(w.visible_at) from (select '' as name union all select g.name from jobs.consumer_group g where g.stream = f.name) reader cross join lateral (
                          select j.visible_at from jobs.job j where j.queue = f.name and j.stream_group = reader.name and j.finished_at is null and j.visible_at >= f.visible_from
                          order by j.visible_at limit 1) w)) as at
                  from jobs.queue f for no key update skip locked) f
            where held.floor_sampled_at is not null and q.name = f.name and q.visible_from < f.at;
    end if;
    update jobs.installation set clock_offset = ahead, clock_read_at = clock + ahead, floor_sampled_at = clock + ahead, floor_writers = writers;
end $$;

create or replace function jobs.delete_expired(out deleted_jobs int, out deleted_signals int, out deleted_messages int, out deleted_records int, out deleted_keys int) language plpgsql set enable_seqscan = off as $$
declare
    clock constant timestamptz := jobs.now();
begin
    delete from jobs.worker_version v where v.present_until < clock;
    delete from jobs.draining_worker w where w.shutdown_until <= clock;
    delete from jobs.key_claim c using (
        select c.queue, c.key from jobs.key_claim c where c.expires_at <= statement_timestamp() order by c.expires_at limit 1000 for update skip locked
    ) due where (c.queue, c.key) = (due.queue, due.key);
    get diagnostics deleted_keys = row_count;
    with finished as (select j.id from jobs.queue q cross join lateral (
                          select j.id from jobs.job j where j.queue = q.name and j.outcome < 'failed'
                             and j.finished_at <= statement_timestamp() - case when q.stream then interval '1 minute' else q.retention end
                             and (j.outcome = 'done' or not exists (select from jobs.pending_effects(j.id)))
                          order by j.finished_at limit 1000 for update skip locked) j),
         dead as (select j.id from jobs.queue q cross join lateral (
                      select j.id from jobs.job j where j.queue = q.name and j.outcome >= 'failed' and j.dead_letter_released_at is not null
                          and not jobs.retained_dead(j.id, j.outcome, j.finished_at, j.dead_letter_released_at, q.retention)
                      order by j.finished_at limit 1000 for update skip locked) j)
    delete from jobs.job j where j.id = any(array(table finished union all table dead));
    get diagnostics deleted_jobs = row_count;
    with due as (select s.queue, s.name, s.sent_at + q.retention as ends_at, q.retention from jobs.signal s join jobs.queue q on q.name = s.queue
                 where s.expires_at < clock order by s.expires_at limit 1000 for update of s skip locked),
         oldest as (select d.queue, (select min(j.enqueued_at) from jobs.job j where j.queue = d.queue and (j.finished_at is null or j.outcome >= 'failed')) as at from due d group by d.queue),
         judged as (merge into jobs.signal s using (select d.*, o.at <= d.ends_at as is_needed from due d join oldest o on o.queue = d.queue) d on s.queue = d.queue and s.name = d.name
                    when matched and d.is_needed then update set expires_at = clock + d.retention
                    when matched then delete returning merge_action() as action)
    select count(*) filter (where j.action = 'DELETE') into deleted_signals from judged j;
    with due as (select o.id from jobs.queue q join jobs.outbox o on o.queue = q.name
                 where o.acknowledged_at is not null and (o.acknowledged_at at time zone 'UTC') + coalesce(o.retention, '0') < statement_timestamp() at time zone 'UTC'
                 order by (o.acknowledged_at at time zone 'UTC') + coalesce(o.retention, '0') limit 1000 for update skip locked),
         gone as (delete from jobs.outbox o using due d where o.id = d.id returning o.queue, o.position, o.accepted_position),
         pruned as (update jobs.queue q set pruned_through = greatest(q.pruned_through, g.position),
                      pruned_accepted_position = case when q.pruned_through = 0 or q.pruned_accepted_position is not null then greatest(q.pruned_accepted_position, g.accepted, 0) end
                    from (select queue, max(position) as position, max(accepted_position) as accepted from gone group by queue) g where q.name = g.queue)
    select count(*) into deleted_messages from gone;
    with due as (select h.name as stream, r.position from jobs.stream h join jobs.queue q on q.name = h.name cross join lateral (
                     select a.position from (
                         select r.position, count(*) filter (where r.sent_at >= statement_timestamp() - q.retention) over (order by r.position) as retained from jobs.stream_record r
                         where r.stream = h.name and r.position >= (select p.first_position from jobs.stream_partition p where p.stream = h.name and h.next_position between p.first_position and p.end_position - 1)) a
                     where a.retained < 1 limit 1000) r),
         gone as (delete from jobs.stream_record r using due d where r.stream = d.stream and r.position = d.position returning r.stream, r.position),
         trimmed as (update jobs.stream_partition p set first_position = g.position + 1 from (select stream, max(position) as position from gone group by stream) g
                     where p.stream = g.stream and g.position between p.first_position and p.end_position - 1)
    select count(*) into deleted_records from gone;
end $$;

create or replace function jobs.maintain() returns interval language plpgsql security definer set search_path = pg_catalog, pg_temp set lock_timeout = '1s' as $$
declare
    idle constant interval := '30 seconds';
    most int;
    appended int;
    expired regclass[];
begin
    if not pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) then
        return idle;
    end if;
    perform jobs.advance_visibility_floor();
    select greatest(d.deleted_jobs, d.deleted_signals, d.deleted_messages, d.deleted_records, d.deleted_keys) into most from jobs.delete_expired() d;
    appended := (select sum(jobs.append_records(h.name)) from jobs.stream h);
    begin
        perform set_config('lock_timeout', '100ms', true);
        lock table only jobs.stream_record in share update exclusive mode;
        expired := array(
            select z.relation
            from (select p.*, h.next_position, h.max_bytes, q.retention,
                         sum(case when h.max_bytes is not null then pg_total_relation_size(p.relation) end) over (partition by p.stream order by p.first_position desc) as newer_bytes
                  from jobs.stream_partition p join jobs.stream h on h.name = p.stream join jobs.queue q on q.name = p.stream) z
            where z.end_position <= z.next_position
              and (z.newer_bytes > z.max_bytes
                   or (select r.position from jobs.stream_record r where r.stream = z.stream and r.position >= z.first_position and r.position < z.end_position
                         and r.sent_at >= statement_timestamp() - z.retention order by r.position desc limit 1) is null));
        perform jobs.drop_partitions(expired);
    exception when lock_not_available then
        null;
    end;
    return case when most >= 1000 or appended > 0 and exists (select from jobs.stream_buffer) then interval '0'
                when exists (select from jobs.queue q cross join lateral (
                    select from jobs.job j where j.queue = q.name and j.outcome < 'failed' and j.finished_at > statement_timestamp() - idle limit 1) j) then interval '1 second'
                else idle end;
end $$;
