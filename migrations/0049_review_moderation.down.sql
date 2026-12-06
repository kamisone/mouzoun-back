DROP INDEX IF EXISTS reviews_status_created_idx;
DROP INDEX IF EXISTS reviews_staff_alert_idx;
ALTER TABLE reviews DROP COLUMN IF EXISTS staff_notified_at;
