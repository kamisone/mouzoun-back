//! Integration tests: one test program (each file a module) instead of one per file, so the
//! whole API and its libraries are linked once, not ~20 times. Run one area with a filter:
//! `cargo test --test it accounts::` (module path) or any test name.

mod common;

mod accounts;
mod analytics;
mod analytics_reports;
mod auth;
mod booking_accommodation;
mod booking_activity;
mod booking_admin;
mod booking_api;
mod booking_trip;
mod catalog;
mod catalog_admin;
mod catalog_categories;
mod crm;
mod email;
mod go_live;
mod health;
mod i18n;
mod inventory;
mod locale_lists;
mod media;
mod media_library;
mod media_usages;
mod migrations;
mod numbering;
mod oidc;
mod outbox;
mod pages;
mod passkeys;
mod reviews;
mod reviews_admin;
mod reviews_privacy;
mod reviews_public;
mod schema;
mod seo;
mod shop;
mod shop_categories;
mod shop_section;
mod stripe;
mod translations;
