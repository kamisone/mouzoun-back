//! The one generator of review markup (schema.org), from the data the page shows.
//!
//! - Counted and marked up: approved `website`/`manual` reviews without an incentive disclosure
//!   (the summary already excludes incentivised ones; their items are skipped here). Nothing from
//!   Google, TripAdvisor or other sites is ever stored, so nothing from them can appear.
//! - Below `reviews.min_count_to_display`, no `aggregateRating` and no `review` at all.
//! - Product-type pages: [`product_fragment`] is merged into the page's `Product` node.
//! - Camp level (home, reviews page): [`campground`]. Google shows **no stars** for a business
//!   reviewing itself (`LocalBusiness`/`Campground`, "self-serving reviews"); the node stays because
//!   it is valid schema.org and other consumers read it.

use serde_json::{Map, Value, json};

use super::public::{Item, Summary};

/// Review items marked up on a product page (the first ones shown).
pub const MAX_REVIEW_NODES: usize = 5;

/// `AggregateRating` of a summary, `None` below the display threshold.
pub fn aggregate(s: &Summary) -> Option<Value> {
    if !s.displayable {
        return None;
    }
    Some(json!({
        "@type": "AggregateRating",
        "ratingValue": s.average?,
        "reviewCount": s.count,
        "bestRating": 5,
        "worstRating": 1,
    }))
}

/// One `Review` node, `None` for an incentivised review or one without text.
pub fn review(item: &Item) -> Option<Value> {
    if item.incentive_disclosure.is_some() {
        return None;
    }
    let body = item.body.as_deref().filter(|b| !b.trim().is_empty())?;
    let mut node = json!({
        "@type": "Review",
        "author": { "@type": "Person", "name": item.display_name },
        "reviewBody": body,
        "reviewRating": {
            "@type": "Rating",
            "ratingValue": item.rating,
            "bestRating": 5,
            "worstRating": 1,
        },
        "inLanguage": item.locale,
    });
    if let Some(at) = item.published_at {
        node["datePublished"] = json!(at.date_naive().to_string());
    }
    if let Some(title) = item.title.as_deref().filter(|t| !t.trim().is_empty()) {
        node["name"] = json!(title);
    }
    Some(node)
}

/// `{aggregateRating, review}` for the `Product` node of a stay, activity, package or shop
/// product: empty below the threshold.
pub fn product_fragment(s: &Summary, shown: &[Item]) -> Value {
    let Some(rating) = aggregate(s) else {
        return json!({});
    };
    let reviews: Vec<Value> = shown
        .iter()
        .filter_map(review)
        .take(MAX_REVIEW_NODES)
        .collect();
    let mut out = Map::new();
    out.insert("aggregateRating".into(), rating);
    if !reviews.is_empty() {
        out.insert("review".into(), Value::Array(reviews));
    }
    Value::Object(out)
}

/// The camp's `Campground` node: name, URL, `sameAs` (Google Business Profile...) and the camp
/// summary's `aggregateRating` when displayable.
pub fn campground(name: &str, url: &str, same_as: &[String], s: &Summary) -> Value {
    let mut node = json!({
        "@context": "https://schema.org",
        "@type": "Campground",
        "name": name,
        "url": url,
    });
    let same_as: Vec<&String> = same_as.iter().filter(|u| !u.is_empty()).collect();
    if !same_as.is_empty() {
        node["sameAs"] = json!(same_as);
    }
    if let Some(r) = aggregate(s) {
        node["aggregateRating"] = r;
    }
    node
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use uuid::Uuid;

    fn summary(count: i64, displayable: bool) -> Summary {
        Summary {
            subject: "product".into(),
            product_id: Some(Uuid::nil()),
            count,
            average: Some(4.7),
            histogram: [0, 0, 0, 1, count - 1],
            criteria: vec![],
            photo_count: 0,
            displayable,
        }
    }

    fn item(rating: i16, incentive: Option<&str>) -> Item {
        Item {
            id: Uuid::now_v7(),
            subject: "product".into(),
            product_id: None,
            product_name: None,
            display_name: "Camille D.".into(),
            country: Some("FR".into()),
            traveller_type: None,
            rating,
            sub_ratings: json!({}),
            title: Some("Magique".into()),
            body: Some("Une nuit magnifique sous les étoiles.".into()),
            locale: "fr".into(),
            verified: true,
            source: "website".into(),
            experience_month: Some("2027-03".into()),
            published_at: Some(Utc::now()),
            photos: vec![],
            reply: None,
            incentive_disclosure: incentive.map(str::to_string),
        }
    }

    #[test]
    fn nothing_below_the_threshold() {
        assert_eq!(
            product_fragment(&summary(2, false), &[item(5, None)]),
            json!({})
        );
        assert!(
            campground("Mouzoun", "https://mouzoun.com", &[], &summary(2, false))
                .get("aggregateRating")
                .is_none()
        );
    }

    #[test]
    fn product_markup_matches_the_summary_and_skips_incentivised_reviews() {
        let items: Vec<Item> = (0..7)
            .map(|i| item(5, (i == 0).then_some("Code promo offert")))
            .collect();
        let f = product_fragment(&summary(12, true), &items);
        assert_eq!(f["aggregateRating"]["reviewCount"], 12);
        assert_eq!(f["aggregateRating"]["ratingValue"], 4.7);
        let reviews = f["review"].as_array().unwrap();
        assert_eq!(reviews.len(), MAX_REVIEW_NODES);
        assert_eq!(reviews[0]["author"]["@type"], "Person");
        assert_eq!(reviews[0]["inLanguage"], "fr");
        assert!(reviews.iter().all(|r| r["reviewRating"]["bestRating"] == 5));
    }

    #[test]
    fn the_campground_links_the_google_profile() {
        let n = campground(
            "Mouzoun",
            "https://mouzoun.com",
            &["https://maps.app.goo.gl/abc".into()],
            &summary(37, true),
        );
        assert_eq!(n["@type"], "Campground");
        assert_eq!(n["sameAs"][0], "https://maps.app.goo.gl/abc");
        assert_eq!(n["aggregateRating"]["reviewCount"], 37);
        assert!(!n.to_string().contains("google.com/maps/reviews"));
    }
}
