CREATE EXTENSION citext;

CREATE DOMAIN amount AS integer CHECK (VALUE > 0);
CREATE DOMAIN tracks AS amount;
CREATE DOMAIN price AS numeric(8, 2);
CREATE TYPE medium AS ENUM ('tape', 'vinyl');

CREATE TABLE sample (
    id integer PRIMARY KEY,
    title citext NOT NULL,
    flagged boolean,
    tracks tracks,
    plays bigint,
    price price,
    loudness double precision,
    cover bytea,
    released date,
    sold_at timestamptz,
    details jsonb,
    tags text [],
    counts bigint [],
    medium medium
);

CREATE TABLE carried (LIKE sample, catalog_note text);

INSERT INTO sample VALUES
(
    1, 'So "What"\ 🎷', true, 5, 9007199254740993, 12.5, -0.5, '\x00ff5c', '1959-08-17', '2026-12-24 01:02:03.456+05',
    '{"note": null, "parts": [1, "b"]}', ARRAY[null, 'a,b', '"\', 'NULL', ''], ARRAY[[1, 9007199254740993], [null, 4]], 'vinyl'
),
(2, '', null, null, null, null, null, null, null, null, null, null, null, null);
