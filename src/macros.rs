//! All 14 upstream camofox-browser search macros.

use url::form_urlencoded;

pub const SUPPORTED_MACROS: &[&str] = &[
    "@google_search",
    "@youtube_search",
    "@amazon_search",
    "@reddit_search",
    "@reddit_subreddit",
    "@wikipedia_search",
    "@twitter_search",
    "@yelp_search",
    "@spotify_search",
    "@netflix_search",
    "@linkedin_search",
    "@instagram_search",
    "@tiktok_search",
    "@twitch_search",
];

fn encode_component(input: &str) -> String {
    form_urlencoded::byte_serialize(input.as_bytes()).collect()
}

pub fn expand_macro(macro_name: &str, query: &str) -> Option<String> {
    let q = encode_component(query);
    let url = match macro_name {
        "@google_search" => format!("https://www.google.com/search?q={q}"),
        "@youtube_search" => format!("https://www.youtube.com/results?search_query={q}"),
        "@amazon_search" => format!("https://www.amazon.com/s?k={q}"),
        "@reddit_search" => format!("https://www.reddit.com/search.json?q={q}&limit=25"),
        "@reddit_subreddit" => {
            let sub = if query.trim().is_empty() { "all" } else { query.trim() };
            let sub_enc = encode_component(sub);
            format!("https://www.reddit.com/r/{sub_enc}.json?limit=25")
        }
        "@wikipedia_search" => format!("https://en.wikipedia.org/wiki/Special:Search?search={q}"),
        "@twitter_search" => format!("https://twitter.com/search?q={q}"),
        "@yelp_search" => format!("https://www.yelp.com/search?find_desc={q}"),
        "@spotify_search" => format!("https://open.spotify.com/search/{q}"),
        "@netflix_search" => format!("https://www.netflix.com/search?q={q}"),
        "@linkedin_search" => {
            format!("https://www.linkedin.com/search/results/all/?keywords={q}")
        }
        "@instagram_search" => format!("https://www.instagram.com/explore/tags/{q}/"),
        "@tiktok_search" => format!("https://www.tiktok.com/search?q={q}"),
        "@twitch_search" => format!("https://www.twitch.tv/search?term={q}"),
        _ => return None,
    };
    Some(url)
}

/// Resolve a navigation target that may be either a direct URL or `@macro query`.
pub fn resolve_url_or_macro(target: &str, explicit_query: Option<&str>) -> String {
    let trimmed = target.trim();
    if trimmed.starts_with('@') {
        if let Some(q) = explicit_query {
            if let Some(expanded) = expand_macro(trimmed, q) {
                return expanded;
            }
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let name = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();
        if let Some(expanded) = expand_macro(name, rest) {
            return expanded;
        }
    }
    trimmed.to_string()
}

/// Returns true if this macro points to a lightweight JSON/static endpoint
/// eligible for the Rust TLS Fast Lane.
pub fn is_fast_lane_macro(macro_name: &str) -> bool {
    matches!(
        macro_name,
        "@reddit_search" | "@reddit_subreddit" | "@wikipedia_search"
    )
}
