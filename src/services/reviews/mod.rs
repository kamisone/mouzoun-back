//! Guest reviews (back/docs/reviews/README.md): requests after the stay, the summary read model,
//! suppression list, emails. Ground rules enforced here: every eligible guest gets the same
//! request (no review gating), no incentive, no review copied from another site.

pub mod emails;
pub mod events;
pub mod form;
pub mod jsonld;
pub mod links;
pub mod moderation;
pub mod notify;
pub mod photos;
pub mod policy;
pub mod privacy;
pub mod public;
pub mod requests;
pub mod settings;
pub mod summary;
pub mod suppressions;
pub mod texts;
pub mod tokens;
pub mod views;
