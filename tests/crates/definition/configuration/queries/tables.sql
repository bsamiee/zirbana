create extension citext;

create domain amount as integer check (value > 0);
create domain tracks as amount;
create domain price as numeric(8, 2);
create type medium as enum ('tape', 'vinyl', '7-inch');

create table sample (
    id integer primary key,
    title citext not null,
    flagged boolean,
    tracks tracks,
    plays bigint,
    price price,
    fee numeric,
    loudness double precision,
    cover bytea,
    code uuid,
    released date,
    sold_at timestamptz,
    length interval,
    details jsonb,
    tags text [],
    counts bigint [],
    medium medium,
    media medium [],
    sides tracks []
);

create table carried (like sample, catalog_note text);

insert into sample values
(
    1, 'So "What"\ 🎷', true, 5, 9007199254740993, 12.5, 12345678901234567890123456789012.5, -0.5, '\x00ff5c', '0198c0de-6f1a-7c3e-9b2d-5a4f3e2d1c0b',
    '1959-08-17', '2026-12-24 01:02:03.456+05', '3 days 04:05:06.5', '{"note": null, "parts": [1, "b"]}', array[null, 'a,b', '"\', 'NULL', ''],
    array[1, 9007199254740993, null], '7-inch', array['tape', null, '7-inch']::medium [], array[4, null]::tracks []
),
(2, '', null, null, null, null, null, null, null, null, null, null, null, null, null, null, null, null, null);
