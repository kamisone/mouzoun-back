//! Outbox events of guest reviews. Payloads carry ids only, except the raw link token of a
//! request email (under `secret`, scrubbed by the dispatcher once the event is done).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::services::outbox::{Event, SECRET_KEY, TokenSecret};

pub mod types {
    /// A request is due: the email with the review link.
    pub const REQUEST_SEND: &str = "review_request.send";
    /// The one reminder (with its own token).
    pub const REQUEST_REMIND: &str = "review_request.remind";
    /// A guest submitted (or edited) reviews: staff notification (batched hourly, immediate for
    /// 1-2 stars).
    pub const SUBMITTED: &str = "review.submitted";
    /// Something public changed (publication, reply, edit of a published review, deletion): the
    /// review caches, product pages and pages with a reviews section are invalidated.
    pub const UPDATED: &str = "review.updated";
    /// First publication: `review_published` to the author (once).
    pub const PUBLISHED: &str = "review.published";
    /// Rejected or unpublished: `review_rejected` with the reason (L111-7-2), and the edit link
    /// when the author may correct it.
    pub const REJECTED: &str = "review.rejected";
    /// First reply: `review_reply` to the author (once, `reviews.reply_email_enabled`).
    pub const REPLIED: &str = "review.replied";
    /// Guest photos whose visibility must follow their moderation: public only when the photo
    /// and its review are approved, private in every other case.
    pub const PHOTOS: &str = "review.photos";
    /// The hourly digest of new reviews for the staff.
    pub const STAFF_DIGEST: &str = "review.staff_digest";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewEvent {
    RequestSend {
        request_id: Uuid,
        token: String,
    },
    RequestRemind {
        request_id: Uuid,
        token: String,
    },
    Submitted {
        review_ids: Vec<Uuid>,
        min_rating: i16,
    },
    Updated {
        review_ids: Vec<Uuid>,
    },
    Published {
        review_id: Uuid,
    },
    Rejected {
        review_id: Uuid,
        /// New edit link token (personal data to remove), never stored in clear.
        edit_token: Option<String>,
    },
    Replied {
        review_id: Uuid,
    },
    Photos {
        media_ids: Vec<Uuid>,
    },
    StaffDigest {
        review_ids: Vec<Uuid>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewPayload {
    #[serde(default)]
    pub review_id: Option<Uuid>,
    #[serde(default)]
    pub review_ids: Vec<Uuid>,
    #[serde(default)]
    pub media_ids: Vec<Uuid>,
    #[serde(default)]
    pub min_rating: Option<i16>,
    #[serde(default)]
    pub secret: Option<TokenSecret>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestPayload {
    pub request_id: Uuid,
    #[serde(default)]
    pub secret: Option<TokenSecret>,
}

impl ReviewEvent {
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::RequestSend { .. } => types::REQUEST_SEND,
            Self::RequestRemind { .. } => types::REQUEST_REMIND,
            Self::Submitted { .. } => types::SUBMITTED,
            Self::Updated { .. } => types::UPDATED,
            Self::Published { .. } => types::PUBLISHED,
            Self::Rejected { .. } => types::REJECTED,
            Self::Replied { .. } => types::REPLIED,
            Self::Photos { .. } => types::PHOTOS,
            Self::StaffDigest { .. } => types::STAFF_DIGEST,
        }
    }

    pub fn parts(&self) -> (&'static str, String, Value) {
        match self {
            Self::RequestSend { request_id, token } | Self::RequestRemind { request_id, token } => {
                (
                    "review_request",
                    request_id.to_string(),
                    json!({ "request_id": request_id, SECRET_KEY: { "token": token } }),
                )
            }
            Self::Submitted {
                review_ids,
                min_rating,
            } => (
                "review",
                review_ids.first().map(Uuid::to_string).unwrap_or_default(),
                json!({ "review_ids": review_ids, "min_rating": min_rating }),
            ),
            Self::Updated { review_ids } | Self::StaffDigest { review_ids } => (
                "review",
                review_ids.first().map(Uuid::to_string).unwrap_or_default(),
                json!({ "review_ids": review_ids }),
            ),
            Self::Published { review_id } | Self::Replied { review_id } => (
                "review",
                review_id.to_string(),
                json!({ "review_id": review_id }),
            ),
            Self::Rejected {
                review_id,
                edit_token,
            } => (
                "review",
                review_id.to_string(),
                match edit_token {
                    Some(token) => {
                        json!({ "review_id": review_id, SECRET_KEY: { "token": token } })
                    }
                    None => json!({ "review_id": review_id }),
                },
            ),
            Self::Photos { media_ids } => (
                "media",
                media_ids.first().map(Uuid::to_string).unwrap_or_default(),
                json!({ "media_ids": media_ids }),
            ),
        }
    }
}

impl From<ReviewEvent> for Event {
    fn from(e: ReviewEvent) -> Self {
        Event::Review(e)
    }
}
