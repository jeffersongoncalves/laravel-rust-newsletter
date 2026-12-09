//! HTML helpers: link extraction and UTM tagging.
//!
//! ponytail: regex over `<a href>` / `<img src>` instead of a DOM parser (PHP uses DOMDocument),
//! so the rest of the markup is kept byte for byte. Unquoted attribute values are not touched.

use std::sync::LazyLock;

use regex::{Captures, Regex};

static ANCHOR_HREF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)(<a\b[^>]*?\bhref\s*=\s*)(?:"([^"]*)"|'([^']*)')"#).expect("valid regex")
});
static IMAGE_SRC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<img\b[^>]*?\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("valid regex")
});

fn is_http(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn decode(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn encode(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn attribute(captures: &Captures<'_>, first: usize) -> String {
    let raw = captures
        .get(first)
        .or_else(|| captures.get(first + 1))
        .map_or("", |m| m.as_str());
    decode(raw)
}

/// The unique `http(s)` URLs of every `<a href>` then every `<img src>`, in document order.
#[must_use]
pub fn extract_urls(html: &str) -> Vec<String> {
    let anchors = ANCHOR_HREF.captures_iter(html).map(|c| attribute(&c, 2));
    let images = IMAGE_SRC.captures_iter(html).map(|c| attribute(&c, 1));
    let mut urls: Vec<String> = Vec::new();
    for url in anchors.chain(images) {
        if is_http(&url) && !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

/// `url` with `utm_source=newsletter`, `utm_medium=email` and `utm_campaign` (when not empty)
/// merged into its query string; existing UTM keys are replaced, the fragment is kept.
#[must_use]
pub fn append_utm(url: &str, campaign: Option<&str>) -> String {
    let (rest, fragment) = url
        .split_once('#')
        .map_or((url, None), |(r, f)| (r, Some(f)));
    let (base, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut set = |key: &str, value: &str| match pairs.iter_mut().find(|(k, _)| k == key) {
        Some(pair) => value.clone_into(&mut pair.1),
        None => pairs.push((key.to_owned(), value.to_owned())),
    };
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        set(&key, &value);
    }
    set("utm_source", "newsletter");
    set("utm_medium", "email");
    if let Some(campaign) = campaign.filter(|c| !c.is_empty()) {
        set("utm_campaign", campaign);
    }
    let query = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(&pairs)
        .finish();
    let mut out = format!("{base}?{query}");
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// Every `http(s)` `<a href>` of `html` passed through [`append_utm`].
#[must_use]
pub fn append_utm_to_links(html: &str, campaign: Option<&str>) -> String {
    ANCHOR_HREF
        .replace_all(html, |captures: &Captures<'_>| {
            let href = attribute(captures, 2);
            if !is_http(&href) {
                return captures[0].to_owned();
            }
            format!(
                "{}\"{}\"",
                &captures[1],
                encode(&append_utm(&href, campaign))
            )
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_unique_http_urls() {
        let html = r#"<p><a href="https://a.test/x?a=1&amp;b=2">a</a> <a href='mailto:x@y'>m</a>
            <a class="btn" href="https://a.test/x?a=1&amp;b=2">dup</a> <img alt="" src="HTTP://img.test/i.png"></p>"#;
        assert_eq!(
            extract_urls(html),
            ["https://a.test/x?a=1&b=2", "HTTP://img.test/i.png"]
        );
    }

    #[test]
    fn appends_utm_parameters() {
        assert_eq!(
            append_utm(
                "https://a.test/p?x=1&utm_source=old#top",
                Some("spring sale")
            ),
            "https://a.test/p?x=1&utm_source=newsletter&utm_medium=email&utm_campaign=spring+sale#top"
        );
        assert_eq!(
            append_utm("https://a.test", None),
            "https://a.test?utm_source=newsletter&utm_medium=email"
        );
        let html = r##"<a href="https://a.test/?q=1" class="x">go</a> <a href="#anchor">in</a>"##;
        assert_eq!(
            append_utm_to_links(html, Some("c")),
            r##"<a href="https://a.test/?q=1&amp;utm_source=newsletter&amp;utm_medium=email&amp;utm_campaign=c" class="x">go</a> <a href="#anchor">in</a>"##
        );
    }
}
