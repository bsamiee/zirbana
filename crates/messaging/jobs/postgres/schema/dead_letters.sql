-- --- [TYPES] ---------------------------------------------------------------------------

create view jobs.dead_letter as
    select j.queue, q.address, j.id, j.attempt, j.outcome as cause, j.failure, j.enqueued_at as enqueued, j.finished_at as finished, j.dead_letter_released_at as released_at,
           j.headers, j.message as payload, coalesce(j.key, j.ordering_key) as key, nullif(j.stream_group, '') as "group", j.stream_position as position
    from jobs.job j join jobs.queue q on q.name = j.queue where q.stored and jobs.is_dead_letter(j, q);

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [READING]

create function jobs.dead_letters(queue text, most int, cause text default null, after_at timestamptz default null, after_id uuid default null, key text default null,
                                  group_name text default null) returns setof json stable
    set plan_cache_mode = force_custom_plan set enable_seqscan = off set enable_bitmapscan = off begin atomic
    select json_object('id': d.id, 'attempt': d.attempt, 'cause': d.cause, 'failure': d.failure, 'enqueued': d.enqueued, 'finished': d.finished, 'released_at': d.released_at, 'key': d.key,
                       'headers': d.headers, 'payload': d.payload, 'stream': case when d.position is not null then json_object('group': d."group", 'position': d.position) end,
                       'pending_effects': json_array(select json_object('key': p.step, 'name': p.name, 'parent': p.parent, 'receipt': p.receipt) from jobs.pending_effect p
                                                     where p.job = d.id order by p.parent nulls first, p.step) returning json)
    from jobs.find_queue(dead_letters.queue, 'read') q cross join lateral (
        select l.* from jobs.dead_letter l
        where l.queue = q.name and (after_at is null or (l.finished, l.id) > (after_at, after_id)) and (dead_letters.cause is null or l.cause = dead_letters.cause::jobs.job_outcome)
          and (dead_letters.key is null or l.key = dead_letters.key) and (group_name is null or l."group" = group_name)
        order by l.finished, l.id limit most
    ) d order by d.finished, d.id;
end;

create function jobs.dead_letter_events(most int, after jsonb default null) returns setof json stable
    set plan_cache_mode = force_custom_plan set enable_seqscan = off set enable_bitmapscan = off begin atomic
    select row_to_json(e) from (
        select d.queue, d.address, d.id, d.finished, d.released_at, d.cause, d.failure, d.key, d."group" from jobs.dead_letter d
        where after is null or (d.queue, d.finished, d.id) > (after->>'queue', (after->>'finished')::timestamptz, (after->>'id')::uuid) order by d.queue, d.finished, d.id limit most) e;
end;

-- --- [RESOLUTION]

create function jobs.replay(queue text, id uuid, finished_at timestamptz) returns text language plpgsql as $$
#variable_conflict use_column
declare
    named constant jobs.queue := jobs.hold_queue(replay.queue);
    letter jobs.job;
begin
    perform from jobs.consumer_group g where (g.stream, g.name) = (select j.queue, j.stream_group from jobs.job j where j.id = replay.id) for update;
    select j.* into letter from jobs.hold_job(replay.id) j where j.queue = named.name and j.finished_at = replay.finished_at and j.outcome >= 'failed' and jobs.is_dead_letter(j, named);
    if not found then
        return 'unavailable';
    end if;
    insert into jobs.key_claim as c (queue, key, job) select named.name, letter.key, letter.id where letter.key is not null
        on conflict (queue, key) do update set job = excluded.job, expires_at = null where c.expires_at <= jobs.now() or c.job = excluded.job;
    if not found and letter.key is not null then
        return 'key_in_use';
    end if;
    perform jobs.prepare_write();
    update jobs.job j set attempt = default, visible_at = jobs.now(), deadline = jobs.now() + j.deadline_after, finished_at = null, outcome = null, failure = null, has_pending_effects = default,
                          dead_letter_released_at = null, settled = null where j.id = letter.id;
    update jobs.job n set visible_at = 'infinity' where n.outcome is null and n.delivery is null and n.id = (
        select f.id from jobs.job f where f.queue = named.name and f.stream_group = letter.stream_group and f.ordering_key = letter.ordering_key and f.finished_at is null
            and f.stream_position > letter.stream_position order by f.stream_position limit 1);
    update jobs.consumer_group g set unfinished_from = letter.stream_position where g.stream = named.name and g.name = letter.stream_group and g.unfinished_from > letter.stream_position;
    perform jobs.notify_workers(named.name);
    return 'queued';
end $$;

create function jobs.release_dead(queue text, id uuid, finished_at timestamptz) returns boolean begin atomic
    with released as (update jobs.job j set dead_letter_released_at = statement_timestamp() from jobs.hold_queue(release_dead.queue) q
        where j.queue = q.name and j.id = release_dead.id and j.finished_at = release_dead.finished_at and jobs.is_dead(j) and j.dead_letter_released_at is null returning j.id)
    select exists (select from released);
end;

create function jobs.discard_dead(queue text, id uuid, finished_at timestamptz) returns boolean begin atomic
    with discarded as (delete from jobs.job j using jobs.hold_queue(discard_dead.queue) q
        where j.queue = q.name and j.id = discard_dead.id and j.finished_at = discard_dead.finished_at and jobs.is_dead_letter(j, q) returning j.id)
    select exists (select from discarded);
end;
