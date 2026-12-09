//! Country of a visitor from their IP address, with the DB-IP "IP to Country Lite" database
//! (CC BY 4.0, <https://db-ip.com>, attribution in docs/analytics/README.md and the cookie
//! policy). The IP is looked up in memory and dropped; only the 2-letter country is kept.
//!
//! The database lives in `ANALYTICS_GEOIP_DIR` and is refreshed by a daily job when it is more
//! than 30 days old (DB-IP publishes a new one each month). Without it, no country is derived.

use std::{
    io::Read,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, SystemTime},
};

use anyhow::Context;
use chrono::{Datelike, Months, Utc};
use maxminddb::{PathElement, Reader};

const FILE: &str = "dbip-country-lite.mmdb";
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);

/// The loaded database, swapped whole when a new month is installed.
type Shared = Arc<RwLock<Option<Arc<Reader<Vec<u8>>>>>>;

#[derive(Clone, Default)]
pub struct Geo {
    dir: Option<PathBuf>,
    reader: Shared,
}

impl Geo {
    /// Opens the database if it is already there (the refresh job downloads it otherwise).
    pub fn new(dir: Option<PathBuf>) -> Self {
        let geo = Self {
            dir,
            reader: Arc::default(),
        };
        if let Some(path) = geo.file()
            && path.is_file()
            && let Err(e) = geo.load(&path)
        {
            tracing::warn!(error = %e, "analytics: country database unreadable");
        }
        geo
    }

    fn file(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join(FILE))
    }

    fn load(&self, path: &Path) -> anyhow::Result<()> {
        let reader = Reader::open_readfile(path)?;
        *self.reader.write().expect("geo lock") = Some(Arc::new(reader));
        Ok(())
    }

    pub fn is_loaded(&self) -> bool {
        self.reader.read().is_ok_and(|r| r.is_some())
    }

    /// The ISO 3166-1 alpha-2 country, upper case.
    pub fn country(&self, ip: IpAddr) -> Option<String> {
        let reader = self.reader.read().ok()?.clone()?;
        let found = reader.lookup(ip).ok()?;
        let path = [PathElement::from("country"), PathElement::from("iso_code")];
        let code: Option<&str> = found.decode_path(&path).ok()?;
        code.filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_alphabetic()))
            .map(str::to_ascii_uppercase)
    }

    /// Downloads this month's database (or last month's, early in the month) when the file is
    /// missing or older than 30 days. Returns whether a new file was installed.
    pub async fn refresh(&self, http: &reqwest::Client) -> anyhow::Result<bool> {
        let (Some(dir), Some(path)) = (self.dir.as_ref(), self.file()) else {
            return Ok(false);
        };
        let fresh = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age < MAX_AGE);
        if fresh {
            if !self.is_loaded() {
                self.load(&path)?;
            }
            return Ok(false);
        }
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let now = Utc::now();
        let months = [Some(now), now.checked_sub_months(Months::new(1))];
        for month in months.into_iter().flatten() {
            let url = format!(
                "https://download.db-ip.com/free/dbip-country-lite-{}-{:02}.mmdb.gz",
                month.year(),
                month.month()
            );
            let res = http
                .get(&url)
                .timeout(Duration::from_secs(120))
                .send()
                .await?;
            if !res.status().is_success() {
                continue;
            }
            let gz = res.bytes().await?;
            let mut bytes = Vec::new();
            flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut bytes)?;
            // Must open before it replaces the current file.
            Reader::from_source(bytes.clone()).context("downloaded database unreadable")?;
            let tmp = dir.join(format!("{FILE}.tmp"));
            std::fs::write(&tmp, &bytes)?;
            std::fs::rename(&tmp, &path)?;
            self.load(&path)?;
            tracing::info!(month = %format!("{}-{:02}", month.year(), month.month()), "analytics: country database updated");
            return Ok(true);
        }
        anyhow::bail!("no DB-IP country database could be downloaded")
    }
}
