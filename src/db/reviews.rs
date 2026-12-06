//! Reviews (0009_content, 0027_shop `order_id`, 0046_reviews): enums mirroring the CHECK
//! constraints. Queries live in `crate::services::reviews`.

use crate::text_enum;

// Reviews copied from other sites (Google, TripAdvisor...) are never stored.
text_enum!(ReviewSource { Website = "website", Manual = "manual" });
text_enum!(ReviewStatus {
    Pending = "pending",
    Approved = "approved",
    Rejected = "rejected",
    Spam = "spam",
    // Taken offline at the end of the retention period.
    Archived = "archived",
});
text_enum!(ReviewSubject { Camp = "camp", Product = "product" });
text_enum!(TravellerType {
    Solo = "solo",
    Couple = "couple",
    Family = "family",
    Friends = "friends",
    Group = "group",
    Business = "business",
});
text_enum!(RejectionReason {
    Insult = "insult",
    PersonalData = "personal_data",
    OffTopic = "off_topic",
    Spam = "spam",
    ConflictOfInterest = "conflict_of_interest",
    NotGenuine = "not_genuine",
    Duplicate = "duplicate",
    Other = "other",
});
text_enum!(ReviewRequestStatus {
    Scheduled = "scheduled",
    Sent = "sent",
    Reminded = "reminded",
    Opened = "opened",
    Completed = "completed",
    Expired = "expired",
    Cancelled = "cancelled",
    Suppressed = "suppressed",
    Bounced = "bounced",
});
text_enum!(ReviewMediaStatus { Pending = "pending", Approved = "approved", Rejected = "rejected" });
text_enum!(ReportReason { Fake = "fake", Offensive = "offensive", PersonalData = "personal_data", Other = "other" });
text_enum!(ReportStatus { Open = "open", Dismissed = "dismissed", Actioned = "actioned" });
text_enum!(SuppressionReason {
    Unsubscribed = "unsubscribed",
    Bounced = "bounced",
    Complaint = "complaint",
    Erasure = "erasure",
});
