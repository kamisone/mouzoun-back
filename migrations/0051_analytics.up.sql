-- 0051_analytics: first-party, consent-aware measurement of the booking and shop funnels
-- (services::analytics, docs/analytics/README.md).
--
-- Privacy by design: no IP address, no user agent, no booking, order or customer id is ever
-- stored here. Sessions are identified by a hash (Level A: daily-salted server hash, Level B: the
-- peppered hash of a random first-party id), visitors only at Level B (consent).

-- ---- Raw events (13 months at most), partitioned by month ---------------------------------------
CREATE TABLE analytics_events (
    id              uuid        NOT NULL,                    -- uuidv7, set by the API
    occurred_at     timestamptz NOT NULL,                    -- server time (client offset applied)
    received_at     timestamptz NOT NULL DEFAULT now(),
    name            text        NOT NULL,
    level           char(1)     NOT NULL CHECK (level IN ('A', 'B')),
    session_key     bytea       NOT NULL,
    visitor_key     bytea,                                   -- Level B only
    funnel          text CHECK (funnel IN ('booking', 'shop')),
    step            smallint CHECK (step BETWEEN 1 AND 4),
    route_name      text,
    path            text,
    locale          text,
    country         char(2),
    region          text,
    device_class    text        NOT NULL CHECK (device_class IN ('mobile', 'tablet', 'desktop', 'other')),
    browser_family  text        NOT NULL,
    os_family       text        NOT NULL,
    referrer_domain text,
    channel         text        NOT NULL,
    utm_source      text,
    utm_medium      text,
    utm_campaign    text,
    utm_content     text,
    utm_term        text,
    item_id         uuid,                                    -- no foreign key: products may be deleted
    item_kind       text CHECK (item_kind IN ('accommodation', 'activity', 'package', 'extra', 'shop_product')),
    item_category   text,
    value_minor     bigint,
    currency        char(3),
    props           jsonb       NOT NULL DEFAULT '{}',
    is_bot          boolean     NOT NULL DEFAULT false,
    is_internal     boolean     NOT NULL DEFAULT false,
    PRIMARY KEY (id, occurred_at),
    CHECK (level = 'B' OR visitor_key IS NULL)
) PARTITION BY RANGE (occurred_at);
CREATE INDEX analytics_events_time_idx    ON analytics_events (occurred_at);
CREATE INDEX analytics_events_funnel_idx  ON analytics_events (funnel, occurred_at) WHERE funnel IS NOT NULL;
CREATE INDEX analytics_events_item_idx    ON analytics_events (item_id, occurred_at) WHERE item_id IS NOT NULL;
CREATE INDEX analytics_events_session_idx ON analytics_events (session_key);

-- ---- Sessions, built by the roll-up job (one row per session and Casablanca day) ---------------
CREATE TABLE analytics_sessions (
    day              date        NOT NULL,
    session_key      bytea       NOT NULL,
    level            char(1)     NOT NULL CHECK (level IN ('A', 'B')),
    visitor_key      bytea,
    is_returning     boolean     NOT NULL DEFAULT false,
    started_at       timestamptz NOT NULL,
    ended_at         timestamptz NOT NULL,
    landing_route    text,
    landing_path     text,
    exit_route       text,
    channel          text        NOT NULL,
    referrer_domain  text,
    utm_source       text,
    utm_medium       text,
    utm_campaign     text,
    device_class     text        NOT NULL,
    browser_family   text        NOT NULL,
    os_family        text        NOT NULL,
    country          char(2),
    locale           text,
    page_views       integer     NOT NULL DEFAULT 0,
    events           integer     NOT NULL DEFAULT 0,
    max_booking_step smallint    NOT NULL DEFAULT 0,
    max_shop_step    smallint    NOT NULL DEFAULT 0,
    -- Seconds between the closed-funnel steps (1→2, 2→3, 3→4), NULL when not reached; the
    -- availability answers up to the first available one (medians of the funnel page).
    booking_s12      integer,
    booking_s23      integer,
    booking_s34      integer,
    shop_s12         integer,
    shop_s23         integer,
    shop_s34         integer,
    date_searches    smallint,
    booked           boolean     NOT NULL DEFAULT false,
    ordered          boolean     NOT NULL DEFAULT false,
    value_minor      bigint      NOT NULL DEFAULT 0,
    is_bot           boolean     NOT NULL DEFAULT false,
    is_internal      boolean     NOT NULL DEFAULT false,
    PRIMARY KEY (day, session_key)
) PARTITION BY RANGE (day);
CREATE INDEX analytics_sessions_visitor_idx ON analytics_sessions (visitor_key) WHERE visitor_key IS NOT NULL;

-- ---- Daily aggregates (25 months at most; the dashboard's default source) ----------------------
-- Dimensions are NOT NULL ('' when unknown) so each day's rows are replaced as a whole.
CREATE TABLE analytics_daily_traffic (
    day              date    NOT NULL,
    level            char(1) NOT NULL,
    channel          text    NOT NULL,
    source           text    NOT NULL DEFAULT '',
    medium           text    NOT NULL DEFAULT '',
    campaign         text    NOT NULL DEFAULT '',
    device_class     text    NOT NULL,
    country          text    NOT NULL DEFAULT '',
    locale           text    NOT NULL DEFAULT '',
    landing_route    text    NOT NULL DEFAULT '',
    sessions         integer NOT NULL,
    visitors         integer NOT NULL DEFAULT 0,   -- Level B only
    returning_visitors integer NOT NULL DEFAULT 0, -- Level B only
    page_views       integer NOT NULL,
    bounces          integer NOT NULL,
    duration_seconds bigint  NOT NULL DEFAULT 0    -- sum; average = duration_seconds / sessions
);
CREATE INDEX analytics_daily_traffic_day_idx ON analytics_daily_traffic (day);

-- One row per day and dimensions, at three grains: item_id NULL and item_kind '' = the whole
-- session's funnel (each session once); item_id NULL and item_kind set = the session's funnel
-- for that kind of product; item_id set = the funnel of that product.
CREATE TABLE analytics_daily_funnel (
    day          date    NOT NULL,
    funnel       text    NOT NULL CHECK (funnel IN ('booking', 'shop')),
    item_id      uuid,
    item_kind    text    NOT NULL DEFAULT '',
    item_category text   NOT NULL DEFAULT '',
    channel      text    NOT NULL,
    source       text    NOT NULL DEFAULT '',
    medium       text    NOT NULL DEFAULT '',
    campaign     text    NOT NULL DEFAULT '',
    device_class text    NOT NULL,
    country      text    NOT NULL DEFAULT '',
    locale       text    NOT NULL DEFAULT '',
    level        char(1) NOT NULL,
    step1        integer NOT NULL DEFAULT 0,   -- closed funnel
    step2        integer NOT NULL DEFAULT 0,
    step3        integer NOT NULL DEFAULT 0,
    step4        integer NOT NULL DEFAULT 0,
    open1        integer NOT NULL DEFAULT 0,   -- open funnel: each step on its own
    open2        integer NOT NULL DEFAULT 0,
    open3        integer NOT NULL DEFAULT 0,
    open4        integer NOT NULL DEFAULT 0,
    paid         integer NOT NULL DEFAULT 0,   -- step 4 split: paid ...
    requests     integer NOT NULL DEFAULT 0,   -- ... or request sent / order placed unpaid
    value_minor  bigint  NOT NULL DEFAULT 0
);
CREATE INDEX analytics_daily_funnel_day_idx ON analytics_daily_funnel (day, funnel);

-- Sessions that reached `step` (closed funnel) but not the next one, per reason seen after it
-- (a session may give several reasons). Same three grains as analytics_daily_funnel.
CREATE TABLE analytics_daily_dropoff (
    day           date     NOT NULL,
    funnel        text     NOT NULL CHECK (funnel IN ('booking', 'shop')),
    step          smallint NOT NULL CHECK (step BETWEEN 1 AND 3),   -- the gap from `step` to `step + 1`
    reason        text     NOT NULL,
    item_id       uuid,
    item_kind     text     NOT NULL DEFAULT '',
    item_category text     NOT NULL DEFAULT '',
    channel       text     NOT NULL DEFAULT '',
    source        text     NOT NULL DEFAULT '',
    medium        text     NOT NULL DEFAULT '',
    campaign      text     NOT NULL DEFAULT '',
    device_class  text     NOT NULL DEFAULT '',
    country       text     NOT NULL DEFAULT '',
    locale        text     NOT NULL DEFAULT '',
    level         char(1)  NOT NULL DEFAULT 'A',
    count         integer  NOT NULL
);
CREATE INDEX analytics_daily_dropoff_day_idx ON analytics_daily_dropoff (day, funnel, step);

-- Look-to-book: what was searched (arrival date, length, party) and whether it could be booked.
CREATE TABLE analytics_daily_demand (
    day          date     NOT NULL,              -- day of the search
    arrival_date date     NOT NULL,
    nights       smallint NOT NULL DEFAULT 0,
    party_size   smallint NOT NULL DEFAULT 0,
    item_id      uuid,
    item_kind    text     NOT NULL DEFAULT '',
    available    boolean  NOT NULL,
    reason       text     NOT NULL DEFAULT '',
    searches     integer  NOT NULL DEFAULT 0,
    bookings     integer  NOT NULL DEFAULT 0
);
CREATE INDEX analytics_daily_demand_day_idx ON analytics_daily_demand (day);
CREATE INDEX analytics_daily_demand_arrival_idx ON analytics_daily_demand (arrival_date);

-- ---- Partitions: the month of `now()` (UTC) and `ahead` more; old ones dropped -----------------
CREATE FUNCTION analytics_ensure_partitions(ahead integer) RETURNS integer
LANGUAGE plpgsql AS $$
DECLARE
    m       date;
    created integer := 0;
    parent  text;
    child   text;
BEGIN
    FOR i IN 0..ahead LOOP
        m := (date_trunc('month', now() AT TIME ZONE 'UTC') + make_interval(months => i))::date;
        FOREACH parent IN ARRAY ARRAY['analytics_events', 'analytics_sessions'] LOOP
            child := parent || '_' || to_char(m, 'YYYYMM');
            IF to_regclass(child) IS NULL THEN
                IF parent = 'analytics_events' THEN
                    EXECUTE format('CREATE TABLE %I PARTITION OF %I FOR VALUES FROM (%L) TO (%L)',
                        child, parent, (m::timestamp AT TIME ZONE 'UTC'),
                        ((m + interval '1 month')::timestamp AT TIME ZONE 'UTC'));
                ELSE
                    EXECUTE format('CREATE TABLE %I PARTITION OF %I FOR VALUES FROM (%L) TO (%L)',
                        child, parent, m, (m + interval '1 month')::date);
                END IF;
                created := created + 1;
            END IF;
        END LOOP;
    END LOOP;
    RETURN created;
END $$;

-- Drops the partitions whose whole month is older than `keep_months` months before the current
-- month (13 → the current month and the 13 before it are kept).
CREATE FUNCTION analytics_drop_partitions(keep_months integer) RETURNS integer
LANGUAGE plpgsql AS $$
DECLARE
    limit_month date := (date_trunc('month', now() AT TIME ZONE 'UTC') - make_interval(months => keep_months))::date;
    r       record;
    dropped integer := 0;
BEGIN
    FOR r IN
        SELECT c.relname
        FROM pg_inherits i
        JOIN pg_class c ON c.oid = i.inhrelid
        JOIN pg_class p ON p.oid = i.inhparent
        WHERE p.relname IN ('analytics_events', 'analytics_sessions')
          AND c.relname ~ '_[0-9]{6}$'
    LOOP
        IF to_date(right(r.relname, 6), 'YYYYMM') < limit_month THEN
            EXECUTE format('DROP TABLE %I', r.relname);
            dropped := dropped + 1;
        END IF;
    END LOOP;
    RETURN dropped;
END $$;

SELECT analytics_ensure_partitions(3);

-- ---- Consent proof ---------------------------------------------------------------------------
-- One row per choice made in the banner or the preferences. `consent_id` is the random id kept
-- in the consent cookie; it is never linked to the analytics visitor id. No IP, no user agent.
-- Deleted 6 months after the consent expired (12 months after it was given).
CREATE TABLE consent_records (
    id             uuid PRIMARY KEY,
    consent_id     uuid        NOT NULL,
    policy_version text        NOT NULL CHECK (length(policy_version) BETWEEN 1 AND 32),
    choices        jsonb       NOT NULL,
    source         text        NOT NULL CHECK (source IN ('banner', 'preferences', 'gpc', 'withdrawal')),
    locale         text REFERENCES locales (code) ON UPDATE CASCADE ON DELETE SET NULL,
    created_at     timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX consent_records_created_idx ON consent_records (created_at);
CREATE INDEX consent_records_consent_idx ON consent_records (consent_id);

-- ---- Channel attribution on the business records (Level B only) -------------------------------
-- {channel, source, medium, campaign, landing_page_route, first_touch_channel, device_class,
-- locale}: no visitor or session id. Goes with the booking or order under their own retention.
ALTER TABLE bookings ADD COLUMN attribution jsonb;
ALTER TABLE orders   ADD COLUMN attribution jsonb;

-- ---- Settings --------------------------------------------------------------------------------
INSERT INTO settings (key, group_name, value_type, value, is_public, description) VALUES
    ('analytics.enabled',                    'analytics', 'boolean', 'true',  true,  'Measure the site''s audience (first party, no third-party tracker)'),
    ('analytics.exempt_mode',                'analytics', 'boolean', 'true',  true,  'Anonymous measurement without consent (CNIL exemption: no identifier on the device)'),
    ('analytics.raw_retention_months',       'analytics', 'number',  '13',    false, 'Months the raw events are kept (13 at most)'),
    ('analytics.aggregate_retention_months', 'analytics', 'number',  '25',    false, 'Months the daily statistics are kept (25 at most)'),
    ('analytics.session_timeout_minutes',    'analytics', 'number',  '30',    true,  'A visit ends after this many minutes without activity'),
    ('analytics.exclude_admins',             'analytics', 'boolean', 'true',  false, 'Do not count the visits of signed-in staff'),
    ('analytics.ga4_measurement_id',         'analytics', 'string',  '""',    true,  'Google Analytics 4 measurement id (optional, only after consent)'),
    ('analytics.google_ads_conversion',      'analytics', 'string',  '""',    true,  'Google Ads conversion (AW-…/label, optional, only after marketing consent)'),
    ('analytics.channel_rules',              'analytics', 'json',    $json$[
        {"match": "maps.google.*", "channel": "maps"},
        {"match": "google.*", "path": "/maps", "channel": "maps"},
        {"match": "maps.app.goo.gl", "channel": "maps"},
        {"match": "maps.apple.com", "channel": "maps"},
        {"match": "waze.com", "channel": "maps"},
        {"match": "google.*", "path": "/travel", "channel": "ota"},
        {"match": "tripadvisor.*", "channel": "ota"},
        {"match": "booking.com", "channel": "ota"},
        {"match": "airbnb.*", "channel": "ota"},
        {"match": "getyourguide.*", "channel": "ota"},
        {"match": "viator.com", "channel": "ota"},
        {"match": "expedia.*", "channel": "ota"},
        {"match": "hostelworld.com", "channel": "ota"},
        {"match": "lonelyplanet.*", "channel": "ota"},
        {"match": "routard.com", "channel": "ota"},
        {"match": "petitfute.*", "channel": "ota"},
        {"match": "mail.google.com", "channel": "email"},
        {"match": "outlook.live.com", "channel": "email"},
        {"match": "outlook.office.com", "channel": "email"},
        {"match": "outlook.office365.com", "channel": "email"},
        {"match": "mail.yahoo.com", "channel": "email"},
        {"match": "webmail.*", "channel": "email"},
        {"match": "facebook.com", "channel": "social"},
        {"match": "fb.com", "channel": "social"},
        {"match": "instagram.com", "channel": "social"},
        {"match": "tiktok.com", "channel": "social"},
        {"match": "youtube.com", "channel": "social"},
        {"match": "youtu.be", "channel": "social"},
        {"match": "pinterest.*", "channel": "social"},
        {"match": "x.com", "channel": "social"},
        {"match": "t.co", "channel": "social"},
        {"match": "twitter.com", "channel": "social"},
        {"match": "linkedin.com", "channel": "social"},
        {"match": "lnkd.in", "channel": "social"},
        {"match": "reddit.com", "channel": "social"},
        {"match": "threads.net", "channel": "social"},
        {"match": "snapchat.com", "channel": "social"},
        {"match": "whatsapp.com", "channel": "social"},
        {"match": "google.*", "channel": "organic_search"},
        {"match": "bing.com", "channel": "organic_search"},
        {"match": "duckduckgo.com", "channel": "organic_search"},
        {"match": "yandex.*", "channel": "organic_search"},
        {"match": "ecosia.org", "channel": "organic_search"},
        {"match": "qwant.com", "channel": "organic_search"},
        {"match": "search.yahoo.com", "channel": "organic_search"},
        {"match": "search.brave.com", "channel": "organic_search"},
        {"match": "startpage.com", "channel": "organic_search"},
        {"match": "baidu.com", "channel": "organic_search"},
        {"match": "naver.com", "channel": "organic_search"}
    ]$json$, false, 'Referrer → channel rules, first match wins (domain, its sub-domains; * = any extension)');

ALTER TABLE settings ADD CONSTRAINT settings_analytics_retention_max CHECK (
    (key <> 'analytics.raw_retention_months'
        OR (jsonb_typeof(value) = 'number' AND (value #>> '{}')::numeric BETWEEN 1 AND 13))
    AND (key <> 'analytics.aggregate_retention_months'
        OR (jsonb_typeof(value) = 'number' AND (value #>> '{}')::numeric BETWEEN 1 AND 25))
);

-- ---- Permissions -----------------------------------------------------------------------------
INSERT INTO permissions (code, module, description) VALUES
    ('analytics.read',   'analytics', 'View the statistics dashboards'),
    ('analytics.export', 'analytics', 'Export statistics as CSV'),
    ('analytics.manage', 'analytics', 'Change the statistics settings')
ON CONFLICT (code) DO NOTHING;

INSERT INTO role_permissions (role_id, permission_code)
SELECT r.id, p.code
FROM roles r
JOIN permissions p ON p.code IN ('analytics.read', 'analytics.export', 'analytics.manage')
WHERE r.code = 'super_admin'
ON CONFLICT DO NOTHING;

INSERT INTO role_permissions (role_id, permission_code)
SELECT r.id, p.code
FROM roles r
JOIN permissions p ON p.code IN ('analytics.read', 'analytics.export')
WHERE r.code = 'manager'
ON CONFLICT DO NOTHING;
