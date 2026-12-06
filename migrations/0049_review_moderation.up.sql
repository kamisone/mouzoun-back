-- Guest reviews, moderation (back/docs/reviews/README.md). 0046 to 0048 stay frozen.

-- Staff alerts: a review is announced once (immediately for 1-2 stars, else in the hourly digest).
ALTER TABLE reviews ADD COLUMN staff_notified_at timestamptz;
UPDATE reviews SET staff_notified_at = created_at;
CREATE INDEX reviews_staff_alert_idx ON reviews (created_at)
    WHERE status = 'pending' AND staff_notified_at IS NULL;

-- The moderation queue and its tabs.
CREATE INDEX reviews_status_created_idx ON reviews (status, created_at DESC);
