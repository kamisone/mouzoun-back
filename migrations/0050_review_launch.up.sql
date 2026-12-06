-- Review launch: the owner confirms, in the go-live checklist, that the review email templates and
-- the reviews policy page were checked in every language; review requests can be turned on only
-- after both (`{"templates": {"by": uuid, "at": ts}, "policy": {...}}`).
INSERT INTO settings (key, group_name, value_type, value, is_public, description) VALUES
    ('reviews.launch_checks', 'reviews', 'json', '{}', false,
     'Go-live confirmations: review email templates and policy page checked (who, when)')
ON CONFLICT (key) DO NOTHING;
