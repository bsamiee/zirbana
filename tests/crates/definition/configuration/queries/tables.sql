CREATE EXTENSION citext;

CREATE DOMAIN amount AS integer CHECK (VALUE > 0);
CREATE DOMAIN tracks AS amount;
CREATE DOMAIN price AS numeric(8, 2);
CREATE TYPE medium AS ENUM ('tape', 'vinyl', '7-inch');

CREATE TABLE sample (
    id integer PRIMARY KEY,
    title citext NOT NULL,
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

CREATE TABLE carried (LIKE sample, catalog_note text);

INSERT INTO sample VALUES
(
    1, 'So "What"\ 🎷', true, 5, 9007199254740993, 12.5, 12345678901234567890123456789012.5, -0.5, '\x00ff5c', '0198c0de-6f1a-7c3e-9b2d-5a4f3e2d1c0b',
    '1959-08-17', '2026-12-24 01:02:03.456+05', '3 days 04:05:06.5', '{"note": null, "parts": [1, "b"]}', ARRAY[null, 'a,b', '"\', 'NULL', ''],
    ARRAY[1, 9007199254740993, null], '7-inch', ARRAY['tape', null, '7-inch']::medium [], ARRAY[4, null]::tracks []
),
(2, '', null, null, null, null, null, null, null, null, null, null, null, null, null, null, null, null, null);
