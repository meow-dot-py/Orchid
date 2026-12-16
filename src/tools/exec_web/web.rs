//! web_search (DuckDuckGo HTML with freshness + status transparency) and
//! SSRF-pinned fetch_url (GitHub auto-raw, Content-Type handling, bounded TTL
//! cache, pagination, metadata, and typed errors).

use crate::profile::config::Limits;
use crate::tools::TOOL_OUTPUT_CAP_BOUNDS;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_LENGTH, CONTENT_TYPE, HOST, USER_AGENT};
use reqwest::redirect::Policy;
use scraper::{Html, Selector};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::Url;

const DDG_HTML_ENDPOINT: &str = "https://html.duckduckgo.com/html/";
const ATTR_URL_MAX_CHARS: usize = 200;
const ATTR_CT_MAX_CHARS: usize = 64;

#[derive(Clone)]
struct CachedPage {
    fetched_at: Instant,
    final_url: String,
    status: u16,
    content_type: String,
    bytes: usize,
    content: String,
    total_chars: usize,
}

fn fetch_cache() -> &'static Mutex<HashMap<String, CachedPage>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedPage>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &str, limits: &Limits) -> Option<CachedPage> {
    if limits.fetch_cache_ttl_s == 0 {
        return None;
    }
    let ttl = Duration::from_secs(limits.fetch_cache_ttl_s);
    let mut guard = fetch_cache().lock().ok()?;
    let now = Instant::now();
    guard.retain(|_, v| now.duration_since(v.fetched_at) < ttl);
    guard
        .get(key)
        .filter(|e| e.bytes <= limits.fetch_max_bytes)
        .cloned()
}

fn cache_put(key: String, entry: CachedPage, limits: &Limits) {
    if limits.fetch_cache_ttl_s == 0
        || limits.fetch_cache_max_entries == 0
        || limits.fetch_cache_max_total_bytes == 0
    {
        return;
    }
    let max_entry = limits.fetch_max_bytes.min(limits.fetch_cache_max_total_bytes);
    if entry.content.len() > max_entry {
        return;
    }
    let Ok(mut guard) = fetch_cache().lock() else {
        return;
    };
    let ttl = Duration::from_secs(limits.fetch_cache_ttl_s);
    let now = Instant::now();
    guard.retain(|_, v| now.duration_since(v.fetched_at) < ttl);
    guard.remove(&key);

    let incoming = entry.content.len();
    loop {
        let total: usize = guard.values().map(|v| v.content.len()).sum();
        if guard.len() < limits.fetch_cache_max_entries
            && total + incoming <= limits.fetch_cache_max_total_bytes
        {
            break;
        }
        let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, v)| v.fetched_at)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        guard.remove(&oldest_key);
    }
    guard.insert(key, entry);
}

fn map_freshness(raw: Option<&str>) -> Result<Option<(&'static str, &'static str)>, String> {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match v.to_ascii_lowercase().as_str() {
        "day" => Ok(Some(("day", "d"))),
        "week" => Ok(Some(("week", "w"))),
        "month" => Ok(Some(("month", "m"))),
        "year" => Ok(Some(("year", "y"))),
        _ => Err(format!(
            "Error [invalid_arg]: Invalid freshness '{v}'. Hint: use one of day, week, month, year."
        )),
    }
}

pub async fn run_web_search(
    query: &str,
    max_results: usize,
    limits: &Limits,
) -> Result<Value, String> {
    run_web_search_opts(query, max_results, None, limits).await
}

pub async fn run_web_search_opts(
    query: &str,
    max_results: usize,
    freshness: Option<&str>,
    limits: &Limits,
) -> Result<Value, String> {
    run_web_search_at(DDG_HTML_ENDPOINT, query, max_results, freshness, limits).await
}

async fn run_web_search_at(
    endpoint: &str,
    query: &str,
    max_results: usize,
    freshness: Option<&str>,
    limits: &Limits,
) -> Result<Value, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("Error [invalid_arg]: Search query cannot be empty. Hint: provide concise search terms.".to_string());
    }
    let fresh = map_freshness(freshness)?;
    let n = max_results.clamp(1, limits.web_search_max_results.max(1));

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(limits.web_timeout_s))
        .no_proxy()
        .build()
        .map_err(|e| format!("Error [client]: HTTP client error: {e}"))?;

    let mut params: Vec<(&str, &str)> = vec![("q", q)];
    if let Some((_, code)) = fresh {
        params.push(("df", code));
    }
    let url = Url::parse_with_params(endpoint, &params)
        .map_err(|e| format!("Error [invalid_arg]: Invalid query: {e}"))?;

    let resp = client
        .get(url)
        .header(
            USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                format!("Error [timeout]: DuckDuckGo search timed out: {e}. Hint: retry once with a shorter query.")
            } else {
                format!("Error [connect]: DuckDuckGo request failed: {e}. Hint: check network connectivity.")
            }
        })?;

    // Check throttling statuses BEFORE `is_success()`, because HTTP 202
    // Accepted has `is_success() == true` and DDG uses 202 for bot challenges.
    if matches!(resp.status().as_u16(), 202 | 429 | 503) {
        return Err(format!(
            "Error [rate_limited]: DuckDuckGo throttled the search (HTTP {}, source_status: throttled). Hint: wait a moment or try a single concise query.",
            resp.status().as_u16()
        ));
    }
    if !resp.status().is_success() {
        return Err(format!(
            "Error [upstream_error]: DuckDuckGo returned HTTP {}. Hint: retry once or try a different query.",
            resp.status()
        ));
    }
    let html = resp
        .text()
        .await
        .map_err(|e| format!("Error [stream_error]: Failed reading search response: {e}"))?;

    if html.contains("anomaly.js") || html.contains("bots use DuckDuckGo") {
        return Err(
            "Error [rate_limited]: DuckDuckGo throttled the search with an anti-bot challenge (source_status: throttled). Hint: wait a moment or avoid rapid consecutive queries."
                .to_string(),
        );
    }

    let doc = Html::parse_document(&html);
    let res_sel = Selector::parse(".result").unwrap();
    let title_sel = Selector::parse("a.result__a").unwrap();
    let snippet_sel = Selector::parse(".result__snippet").unwrap();

    let mut entries = Vec::new();
    for (idx, item) in doc.select(&res_sel).take(n).enumerate() {
        let Some(a) = item.select(&title_sel).next() else {
            continue;
        };
        let title = a.text().collect::<Vec<_>>().join("").trim().to_string();
        let mut href = a.value().attr("href").unwrap_or("").to_string();
        if href.starts_with("//") {
            href = format!("https:{href}");
        }
        if let Ok(parsed) = Url::parse(&href) {
            if parsed.path() == "/l/" {
                if let Some((_, uddg)) = parsed.query_pairs().find(|(k, _)| k == "uddg") {
                    href = uddg.into_owned();
                }
            }
        }
        let body = item
            .select(&snippet_sel)
            .next()
            .map(|s| s.text().collect::<Vec<_>>().join("").trim().to_string())
            .unwrap_or_default();
        entries.push(format!("{}. **{title}**\n   {href}\n   {body}", idx + 1));
    }

    if entries.is_empty() {
        Ok(json!({
            "output": "[web_search status: empty] No web results found. Try broader or different terms.",
            "source_status": "empty"
        }))
    } else {
        let fresh_note = fresh.map(|(label, _)| format!(" · freshness: {label}")).unwrap_or_default();
        // Whole results only, as many as fit, so truncation never cuts the
        // closing tag.
        let cap = limits.tool_output_max_chars.clamp(TOOL_OUTPUT_CAP_BOUNDS.0, TOOL_OUTPUT_CAP_BOUNDS.1);
        let found = entries.len();
        let mut room = cap.saturating_sub(200);
        let mut body = String::new();
        let mut shown = 0;
        for e in &entries {
            let mut e = neutralize_wrapper(e);
            let len = e.chars().count() + 2;
            if len > room {
                if shown > 0 {
                    break;
                }
                e = e.chars().take(room.saturating_sub(2)).collect();
            }
            room = room.saturating_sub(len);
            body.push_str("\n\n");
            body.push_str(&e);
            shown += 1;
        }
        let left_out = if shown < found { format!(" of {found}, the rest didn't fit") } else { String::new() };
        Ok(json!({
            "output": format!(
                "[web_search status: ok · {shown} results{left_out}{fresh_note}]\n<untrusted_web_content source=\"web_search\">{body}\n</untrusted_web_content>"
            ),
            "source_status": "ok"
        }))
    }
}

/// Rewrite `github.com/{owner}/{repo}/blob/{ref}/{path...}` and `/raw/` URLs
/// to `raw.githubusercontent.com/{owner}/{repo}/{ref}/{path...}` so `fetch_url`
/// gets raw file content instead of GitHub site chrome. Never rewrites `/tree/`,
/// `/issues/`, `/pull/`, trailing-slash dirs, or custom ports.
pub fn rewrite_github_raw_url(url: &Url) -> Option<Url> {
    if !matches!(url.scheme(), "http" | "https") || url.port().is_some() {
        return None;
    }
    let host = url.host_str()?;
    if !matches!(host, "github.com" | "www.github.com") {
        return None;
    }
    let segs: Vec<&str> = url.path_segments()?.collect();
    if segs.len() < 5 {
        return None;
    }
    if segs[0].is_empty() || segs[1].is_empty() || segs[3].is_empty() {
        return None;
    }
    if !matches!(segs[2], "blob" | "raw") {
        return None;
    }
    // Reject trailing-slash directory-like paths (`.../blob/main/`) and empty rest.
    if segs.last().is_none_or(|s| s.is_empty()) || !segs[4..].iter().any(|s| !s.is_empty()) {
        return None;
    }
    let rest = segs[3..].join("/");
    Url::parse(&format!(
        "https://raw.githubusercontent.com/{}/{}/{rest}",
        segs[0], segs[1]
    ))
    .ok()
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_v4(v4);
            }
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return false;
            }
            let segs = v6.segments();
            // Unique local fc00::/7
            if (segs[0] & 0xfe00) == 0xfc00 {
                return false;
            }
            // Link-local fe80::/10
            if (segs[0] & 0xffc0) == 0xfe80 {
                return false;
            }
            // Documentation 2001:db8::/32
            if segs[0] == 0x2001 && segs[1] == 0x0db8 {
                return false;
            }
            true
        }
    }
}

pub(crate) fn is_public_v4(v4: Ipv4Addr) -> bool {
    if v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || v4.is_multicast()
    {
        return false;
    }
    let o = v4.octets();
    // 0.0.0.0/8 ("this" network)
    if o[0] == 0 {
        return false;
    }
    // CGNAT 100.64.0.0/10
    if o[0] == 100 && (o[1] & 0b1100_0000) == 64 {
        return false;
    }
    // Benchmarking 198.18.0.0/15
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return false;
    }
    // Reserved 240.0.0.0/4
    if o[0] >= 240 {
        return false;
    }
    true
}

pub async fn resolve_and_validate_url(target: &Url) -> Result<(String, SocketAddr), String> {
    resolve_and_validate_url_inner(target, false).await
}

async fn resolve_and_validate_url_inner(
    target: &Url,
    allow_loopback: bool,
) -> Result<(String, SocketAddr), String> {
    if !matches!(target.scheme(), "http" | "https") {
        return Err("Error [invalid_url]: Only http:// and https:// URLs are allowed. Hint: pass a full http:// or https:// URL.".to_string());
    }
    let host = target.host_str().ok_or_else(|| {
        "Error [invalid_url]: URL is missing a host. Hint: pass a full http:// or https:// URL."
            .to_string()
    })?;
    let host_low = host.trim_matches(['[', ']']).to_lowercase();
    if !allow_loopback
        && matches!(
            host_low.as_str(),
            "localhost" | "127.0.0.1" | "::1" | "0.0.0.0"
        )
    {
        return Err(format!(
            "Error [blocked]: Blocked loopback host: {host}. Hint: fetch_url only allows public http/https URLs."
        ));
    }

    let port = target.port_or_known_default().ok_or_else(|| {
        "Error [invalid_url]: Unsupported URL scheme. Hint: use http:// or https://.".to_string()
    })?;

    if let Ok(ip) = host_low.parse::<IpAddr>() {
        if !allow_loopback && !is_public_ip(ip) {
            return Err(format!(
                "Error [blocked]: Blocked non-public IP {ip} for host {host}. Hint: fetch_url only allows public http/https URLs."
            ));
        }
        return Ok((host_low, SocketAddr::new(ip, port)));
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host_low.as_str(), port))
        .await
        .map_err(|e| {
            format!("Error [dns]: DNS resolution failed for {host}: {e}. Hint: check the hostname or search with web_search.")
        })?
        .collect();

    if addrs.is_empty() {
        return Err(format!(
            "Error [dns]: DNS resolution returned no addresses for {host}. Hint: check the hostname or search with web_search."
        ));
    }
    if !allow_loopback {
        for addr in &addrs {
            if !is_public_ip(addr.ip()) {
                return Err(format!(
                    "Error [blocked]: Blocked non-public IP {} for host {host}. Hint: fetch_url only allows public http/https URLs.",
                    addr.ip()
                ));
            }
        }
    }
    Ok((host_low, addrs[0]))
}

fn sanitize_content_type(raw: &str) -> String {
    raw.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '/' | '.' | '+' | '-'))
        .take(ATTR_CT_MAX_CHARS)
        .collect()
}

fn is_binary_mime(ct: &str) -> bool {
    (ct.starts_with("image/") && ct != "image/svg+xml")
        || ct.starts_with("audio/")
        || ct.starts_with("video/")
        || ct.starts_with("font/")
        || matches!(
            ct,
            "application/pdf"
                | "application/octet-stream"
                | "application/zip"
                | "application/gzip"
                | "application/x-gzip"
                | "application/wasm"
        )
}

fn escape_xml_attr(raw: &str, max_escaped_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_escaped_chars));
    let mut count = 0usize;
    let limit = max_escaped_chars.saturating_sub(1);
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        let piece: &str = match ch {
            '&' => "&amp;",
            '"' => "&quot;",
            '<' => "&lt;",
            '>' => "&gt;",
            _ => {
                if count + 1 > max_escaped_chars {
                    if count > limit {
                        out.pop();
                    }
                    out.push('…');
                    return out;
                }
                out.push(ch);
                count += 1;
                continue;
            }
        };
        let plen = piece.chars().count();
        if count + plen > max_escaped_chars {
            while count > limit {
                out.pop();
                count -= 1;
            }
            out.push('…');
            return out;
        }
        out.push_str(piece);
        count += plen;
    }
    out
}

/// Page text can't open or close the wrapper that marks it as untrusted: the
/// tag's `<` becomes `&lt;` (decision 0043). Done on the whole text, before
/// paging, so a page boundary can't split the tag past it.
fn neutralize_wrapper(text: &str) -> String {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    TAG.get_or_init(|| regex::Regex::new(r"(?i)<(\s*/?\s*untrusted_web_content)").expect("valid regex"))
        .replace_all(text, "&lt;$1")
        .into_owned()
}

fn classify_http_error(status: u16, final_url: &str) -> String {
    match status {
        401 | 403 => format!(
            "Error [forbidden]: HTTP {status} for {final_url}. Hint: page may require authentication or block automated fetches; try another source."
        ),
        404 | 410 => format!(
            "Error [not_found]: HTTP {status} for {final_url}. Hint: verify the URL or search with web_search."
        ),
        429 => format!(
            "Error [rate_limited]: HTTP 429 for {final_url}. Hint: wait a moment or try a different source."
        ),
        500..=599 => format!(
            "Error [upstream_error]: HTTP {status} for {final_url}. Hint: server error; retry once or use another source."
        ),
        _ => format!(
            "Error [http_error]: HTTP {status} for {final_url}. Hint: check the URL or try another source."
        ),
    }
}

pub async fn run_fetch_url(raw_url: &str, limits: &Limits) -> Result<Value, String> {
    let cap = limits
        .tool_output_max_chars
        .clamp(TOOL_OUTPUT_CAP_BOUNDS.0, TOOL_OUTPUT_CAP_BOUNDS.1);
    run_fetch_url_opts(raw_url, 0, None, cap, limits, true).await
}

pub async fn run_fetch_url_opts(
    raw_url: &str,
    offset: usize,
    max_chars: Option<usize>,
    output_cap: usize,
    limits: &Limits,
    github_raw: bool,
) -> Result<Value, String> {
    run_fetch_url_inner(raw_url, offset, max_chars, output_cap, limits, github_raw, false).await
}

async fn run_fetch_url_inner(
    raw_url: &str,
    offset: usize,
    max_chars: Option<usize>,
    output_cap: usize,
    limits: &Limits,
    github_raw: bool,
    allow_loopback: bool,
) -> Result<Value, String> {
    let trimmed_url = raw_url.trim();
    let parsed = Url::parse(trimmed_url).map_err(|_| {
        "Error [invalid_url]: Only http:// and https:// URLs are allowed. Hint: pass a valid http:// or https:// URL."
            .to_string()
    })?;
    let mut target = if github_raw {
        rewrite_github_raw_url(&parsed).unwrap_or(parsed)
    } else {
        parsed
    };
    let cache_key = target.as_str().to_string();

    let (page, cached) = if let Some(hit) = cache_get(&cache_key, limits) {
        (hit, true)
    } else {
        let fetched = fetch_and_extract(&mut target, limits, allow_loopback).await?;
        cache_put(cache_key, fetched.clone(), limits);
        (fetched, false)
    };

    if offset > 0 && offset >= page.total_chars {
        return Err(format!(
            "Error [invalid_range]: offset {offset} is past end of content ({} chars). Hint: pass offset < {} (or 0 to start from the beginning).",
            page.total_chars, page.total_chars
        ));
    }

    let url_attr = escape_xml_attr(trimmed_url, ATTR_URL_MAX_CHARS);
    let final_attr = if page.final_url != trimmed_url {
        format!(
            " final_url=\"{}\"",
            escape_xml_attr(&page.final_url, ATTR_URL_MAX_CHARS)
        )
    } else {
        String::new()
    };
    let ct_attr = if page.content_type.is_empty() {
        String::new()
    } else {
        format!(" content_type=\"{}\"", page.content_type)
    };
    let open_tag = format!(
        "<untrusted_web_content url=\"{url_attr}\"{final_attr} status=\"{}\"{ct_attr} bytes=\"{}\">",
        page.status, page.bytes
    );
    let close_tag = "\n</untrusted_web_content>";
    let worst_footer = format!(
        "\n[Showing chars {}–{} of {} ({} more). Call fetch_url with offset={} to continue.]",
        page.total_chars, page.total_chars, page.total_chars, page.total_chars, page.total_chars
    );
    let exact_overhead = open_tag.chars().count() + 1 + close_tag.chars().count() + worst_footer.chars().count();
    let avail = output_cap.saturating_sub(exact_overhead);
    let slice_max = max_chars.unwrap_or(avail).clamp(1, avail.max(1));

    let chunk: String = page.content.chars().skip(offset).take(slice_max).collect();
    let chunk_chars = chunk.chars().count();
    let end = offset + chunk_chars;
    let has_more = end < page.total_chars;

    let footer = if has_more {
        let remaining = page.total_chars - end;
        format!(
            "\n[Showing chars {offset}–{end} of {} ({remaining} more). Call fetch_url with offset={end} to continue.]",
            page.total_chars
        )
    } else if offset > 0 {
        format!("\n[Showing chars {offset}–{end} of {} (end of content).]", page.total_chars)
    } else {
        String::new()
    };

    let output = format!("{open_tag}\n{chunk}{close_tag}{footer}");

    Ok(json!({
        "output": output,
        "status": page.status,
        "final_url": page.final_url,
        "content_type": page.content_type,
        "bytes": page.bytes,
        "offset": offset,
        "end": end,
        "total_chars": page.total_chars,
        "has_more": has_more,
        "cached": cached,
    }))
}

async fn fetch_and_extract(
    target: &mut Url,
    limits: &Limits,
    allow_loopback: bool,
) -> Result<CachedPage, String> {
    let max_hops = limits.fetch_max_hops.max(1);
    let mut final_status = 200u16;
    let mut content_type = String::new();
    let mut data: Vec<u8> = Vec::new();

    for hop in 0..max_hops {
        let (host, pinned_addr) = resolve_and_validate_url_inner(target, allow_loopback).await?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(limits.web_timeout_s))
            .redirect(Policy::none())
            .no_proxy()
            .resolve(&host, pinned_addr)
            .build()
            .map_err(|e| format!("Error [client]: HTTP client error: {e}"))?;

        let mut headers = HeaderMap::new();
        headers.insert(
            USER_AGENT,
            HeaderValue::from_static("Orchid-Local-Studio/1.0"),
        );
        if let Some(authority) = target.host_str() {
            let host_hdr = if let Some(p) = target.port() {
                format!("{authority}:{p}")
            } else {
                authority.to_string()
            };
            if let Ok(hv) = HeaderValue::from_str(&host_hdr) {
                headers.insert(HOST, hv);
            }
        }

        let resp = client
            .get(target.clone())
            .headers(headers)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    format!("Error [timeout]: Request to {} timed out: {e}. Hint: retry once or try another source.", target)
                } else {
                    format!("Error [connect]: HTTP request to {} failed: {e}. Hint: host may be unreachable or refused connection.", target)
                }
            })?;

        if resp.status().is_redirection() {
            if hop + 1 == max_hops {
                return Err(format!(
                    "Error [redirects]: Too many redirects (>{max_hops}) starting from {}. Hint: fetch the final destination URL directly.",
                    target
                ));
            }
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    "Error [redirects]: Redirect response missing Location header. Hint: try another URL."
                        .to_string()
                })?;
            *target = target.join(loc).map_err(|e| {
                format!("Error [redirects]: Invalid redirect URL '{loc}': {e}. Hint: try another URL.")
            })?;
            continue;
        }

        final_status = resp.status().as_u16();
        if !resp.status().is_success() {
            return Err(classify_http_error(final_status, target.as_str()));
        }

        content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(sanitize_content_type)
            .unwrap_or_default();

        if is_binary_mime(&content_type) {
            return Err(format!(
                "Error [unsupported_content]: Binary or non-text content ({content_type}) cannot be read by fetch_url. Hint: look for an HTML, text, Markdown, or JSON version of the resource."
            ));
        }

        if let Some(len) = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
        {
            if len > limits.fetch_max_bytes {
                return Err(format!(
                    "Error [too_large]: Page reports {len} bytes, exceeding the {} byte fetch cap. Hint: look for a smaller or raw text resource.",
                    limits.fetch_max_bytes
                ));
            }
        }

        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|e| {
                format!("Error [stream_error]: Stream read error: {e}. Hint: retry the fetch once.")
            })?;
            if data.len() + chunk.len() > limits.fetch_max_bytes {
                return Err(format!(
                    "Error [too_large]: Page exceeds {} bytes. Hint: look for a smaller or raw text resource.",
                    limits.fetch_max_bytes
                ));
            }
            data.extend_from_slice(&chunk);
        }
        break;
    }

    // Post-stream binary check runs BEFORE content-type dispatch so binary data
    // sent without a Content-Type header is never passed to HTML extraction.
    if data.iter().take(8192).any(|&b| b == 0) {
        return Err(
            "Error [unsupported_content]: Response contains binary data (NUL bytes) and cannot be read as text. Hint: fetch a text, Markdown, HTML, or JSON URL instead."
                .to_string(),
        );
    }

    let bytes = data.len();
    let content = if data.is_empty() {
        "(Empty response body)".to_string()
    } else if content_type.is_empty()
        || content_type == "text/html"
        || content_type == "application/xhtml+xml"
    {
        let html_text = String::from_utf8_lossy(&data).into_owned();
        let extracted = tokio::task::spawn_blocking(move || extract_readable_markdown(&html_text))
            .await
            .map_err(|e| format!("Error [stream_error]: HTML extraction failed: {e}"))?;
        if extracted.trim().is_empty() {
            "(Could not extract readable content from page)".to_string()
        } else {
            extracted
        }
    } else {
        let raw = String::from_utf8_lossy(&data);
        raw.strip_prefix('\u{feff}')
            .unwrap_or(&raw)
            .replace("\r\n", "\n")
            .trim_end()
            .to_string()
    };

    let content = neutralize_wrapper(&content);
    let total_chars = content.chars().count();
    Ok(CachedPage {
        fetched_at: Instant::now(),
        final_url: target.to_string(),
        status: final_status,
        content_type,
        bytes,
        content,
        total_chars,
    })
}

/// Tags whose content is never part of a page's readable text.
pub(crate) const NON_CONTENT_TAGS: &[&str] = &[
    "script", "style", "noscript", "svg", "nav", "footer", "aside", "iframe", "head", "template",
    "form", "button",
];

/// DOM-based readable extraction: pick the main content element (or `<body>`),
/// then convert to Markdown while skipping non-content tags.
pub fn extract_readable_markdown(raw_html: &str) -> String {
    let doc = Html::parse_document(raw_html);
    let content_html = ["main", "article", "[role='main']", "body"]
        .iter()
        .filter_map(|sel| Selector::parse(sel).ok())
        .find_map(|sel| doc.select(&sel).next().map(|el| el.html()))
        .unwrap_or_else(|| raw_html.to_string());

    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(NON_CONTENT_TAGS.to_vec())
        .build();
    let md = converter.convert(&content_html).unwrap_or_default();
    collapse_blank_lines(&md)
}

pub(crate) fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank_run = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out.trim().to_string()
}

#[cfg(test)]
#[path = "web_tests.rs"]
mod tests;
