//! The user agent, reduced to device class, browser family and OS family (and whether it is a
//! known bot). The user agent itself is never stored.

use std::sync::LazyLock;

/// Bot patterns: the `isbot` crate (MIT), a Rust port of the maintained `isbot` list
/// (omrilotan/isbot), plus headless-browser markers.
static BOTS: LazyLock<isbot::Bots> = LazyLock::new(|| {
    let mut bots = isbot::Bots::default();
    bots.append(&[
        "headlesschrome",
        "phantomjs",
        "electron/",
        "lighthouse",
        "pagespeed",
    ]);
    bots
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub device_class: &'static str,
    pub browser_family: &'static str,
    pub os_family: &'static str,
    pub is_bot: bool,
}

pub fn parse(ua: &str) -> Agent {
    let l = ua.to_ascii_lowercase();
    let is_bot = ua.trim().is_empty() || BOTS.is_bot(ua);
    let os_family = if l.contains("iphone") || l.contains("ipad") || l.contains("ipod") {
        "ios"
    } else if l.contains("android") {
        "android"
    } else if l.contains("cros") {
        "chromeos"
    } else if l.contains("windows") {
        "windows"
    } else if l.contains("mac os x") || l.contains("macintosh") {
        "macos"
    } else if l.contains("linux") {
        "linux"
    } else {
        "other"
    };
    let browser_family = if l.contains("edg/") || l.contains("edga/") || l.contains("edgios/") {
        "edge"
    } else if l.contains("opr/") || l.contains("opera") {
        "opera"
    } else if l.contains("samsungbrowser") {
        "samsung"
    } else if l.contains("firefox/") || l.contains("fxios/") {
        "firefox"
    } else if l.contains("chrome/") || l.contains("crios/") || l.contains("chromium/") {
        "chrome"
    } else if l.contains("safari/") && (l.contains("version/") || os_family == "ios") {
        "safari"
    } else {
        "other"
    };
    let tablet = l.contains("ipad")
        || l.contains("tablet")
        || (l.contains("android") && !l.contains("mobile"));
    let device_class = if is_bot && os_family == "other" {
        "other"
    } else if tablet {
        "tablet"
    } else if l.contains("mobi") || l.contains("iphone") || l.contains("ipod") {
        "mobile"
    } else if matches!(os_family, "windows" | "macos" | "linux" | "chromeos") {
        "desktop"
    } else {
        "other"
    };
    Agent {
        device_class,
        browser_family,
        os_family,
        is_bot,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents() {
        let iphone = parse(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1",
        );
        assert_eq!(
            (
                iphone.device_class,
                iphone.browser_family,
                iphone.os_family,
                iphone.is_bot
            ),
            ("mobile", "safari", "ios", false)
        );
        let android = parse(
            "Mozilla/5.0 (Linux; Android 14; SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Mobile Safari/537.36",
        );
        assert_eq!(
            (
                android.device_class,
                android.browser_family,
                android.os_family
            ),
            ("mobile", "chrome", "android")
        );
        let tab = parse(
            "Mozilla/5.0 (Linux; Android 13; SM-X200) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36",
        );
        assert_eq!(tab.device_class, "tablet");
        let win = parse(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36 Edg/124.0.0.0",
        );
        assert_eq!(
            (win.device_class, win.browser_family, win.os_family),
            ("desktop", "edge", "windows")
        );
        let ff = parse(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 14.4; rv:125.0) Gecko/20100101 Firefox/125.0",
        );
        assert_eq!((ff.browser_family, ff.os_family), ("firefox", "macos"));
        for bot in [
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/124.0.0.0 Safari/537.36",
            "curl/8.4.0",
            "python-requests/2.31",
            "",
        ] {
            assert!(parse(bot).is_bot, "{bot}");
        }
    }
}
