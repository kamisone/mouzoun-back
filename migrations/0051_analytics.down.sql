DELETE FROM role_permissions WHERE permission_code IN ('analytics.read', 'analytics.export', 'analytics.manage');
DELETE FROM permissions WHERE code IN ('analytics.read', 'analytics.export', 'analytics.manage');

ALTER TABLE settings DROP CONSTRAINT IF EXISTS settings_analytics_retention_max;
DELETE FROM settings WHERE key LIKE 'analytics.%';

ALTER TABLE orders   DROP COLUMN IF EXISTS attribution;
ALTER TABLE bookings DROP COLUMN IF EXISTS attribution;

DROP TABLE IF EXISTS consent_records;
DROP FUNCTION IF EXISTS analytics_drop_partitions(integer);
DROP FUNCTION IF EXISTS analytics_ensure_partitions(integer);
DROP TABLE IF EXISTS analytics_daily_demand;
DROP TABLE IF EXISTS analytics_daily_dropoff;
DROP TABLE IF EXISTS analytics_daily_funnel;
DROP TABLE IF EXISTS analytics_daily_traffic;
DROP TABLE IF EXISTS analytics_sessions;   -- drops its partitions
DROP TABLE IF EXISTS analytics_events;
