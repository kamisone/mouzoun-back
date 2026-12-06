-- Review requests stay off until the owner turns them on (go-live checklist): the review form,
-- moderation and public display must be in place before guests are emailed.
UPDATE settings SET value = 'false'::jsonb WHERE key = 'reviews.request.enabled';
