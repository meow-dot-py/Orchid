//! web_search (DuckDuckGo HTML) and SSRF-pinned fetch_url with readable extraction.

use crate::profile::config::Limits;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, HOST, USER_AGENT};
use reqwest::redirect::Policy;
use scraper::{Html, Selector};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use url::Url;

pub async fn run_web_search(
    query: &str,
    max_results: usize,
    limits: &Limits,
) -> Result<Value, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("Search query cannot be empty".to_string());
    }
    let n = max_results.clamp(1, limits.web_search_max_results.max(1));

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(limits.web_timeout_s))
        .no_proxy()
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let url = Url::parse_with_params("https://html.duckduckgo.com/html/", &[("q", q)])
        .map_err(|e| format!("Invalid query: {e}"))?;

    let resp = client
        .get(url)
        .header(
            USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .send()
        .await
        .map_err(|e| format!("DuckDuckGo request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("DuckDuckGo returned HTTP {}", resp.status()));
    }
    let html = resp
        .text()
        .await
        .map_err(|e| format!("Failed reading search response: {e}"))?;

    if html.contains("anomaly.js") || html.contains("bots use DuckDuckGo") {
        return Err("DuckDuckGo presented an anti-bot challenge; web_search blocked.".to_string());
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
        Ok(json!({ "output": "No web results found." }))
    } else {
        Ok(json!({ "output": entries.join("\n\n") }))
    }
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
    if !matches!(target.scheme(), "http" | "https") {
        return Err("Only http:// and https:// URLs are allowed".to_string());
    }
    let host = target
        .host_str()
        .ok_or_else(|| "Only http:// and https:// URLs are allowed".to_string())?;
    let host_low = host.trim_matches(['[', ']']).to_lowercase();
    if matches!(
        host_low.as_str(),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0"
    ) {
        return Err(format!("Blocked loopback host: {host}"));
    }

    let port = target
        .port_or_known_default()
        .ok_or_else(|| "Unsupported URL scheme".to_string())?;

    if let Ok(ip) = host_low.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err(format!("Blocked non-public IP {ip} for host {host}"));
        }
        return Ok((host_low, SocketAddr::new(ip, port)));
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host_low.as_str(), port))
        .await
        .map_err(|e| format!("DNS resolution failed for {host}: {e}"))?
        .collect();

    if addrs.is_empty() {
        return Err(format!("DNS resolution returned no addresses for {host}"));
    }
    for addr in &addrs {
        if !is_public_ip(addr.ip()) {
            return Err(format!(
                "Blocked non-public IP {} for host {host}",
                addr.ip()
            ));
        }
    }
    Ok((host_low, addrs[0]))
}

pub async fn run_fetch_url(raw_url: &str, limits: &Limits) -> Result<Value, String> {
    let mut target = Url::parse(raw_url.trim())
        .map_err(|_| "Only http:// and https:// URLs are allowed".to_string())?;
    let mut html_text = String::new();

    let max_hops = limits.fetch_max_hops.max(1);
    for hop in 0..max_hops {
        let (host, pinned_addr) = resolve_and_validate_url(&target).await?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(limits.web_timeout_s))
            .redirect(Policy::none())
            .no_proxy()
            .resolve(&host, pinned_addr)
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;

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
            .map_err(|e| format!("HTTP request failed: {e}"))?;

        if resp.status().is_redirection() {
            if hop + 1 == max_hops {
                return Err("Too many redirects".to_string());
            }
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Redirect missing Location header".to_string())?;
            target = target
                .join(loc)
                .map_err(|e| format!("Invalid redirect URL: {e}"))?;
            continue;
        }

        if !resp.status().is_success() {
            return Err(format!("HTTP error {}", resp.status()));
        }

        let mut data = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|e| format!("Stream read error: {e}"))?;
            if data.len() + chunk.len() > limits.fetch_max_bytes {
                return Err(format!("Page exceeds {} bytes", limits.fetch_max_bytes));
            }
            data.extend_from_slice(&chunk);
        }
        html_text = String::from_utf8_lossy(&data).into_owned();
        break;
    }

    let extracted = tokio::task::spawn_blocking(move || extract_readable_markdown(&html_text))
        .await
        .map_err(|e| format!("HTML extraction failed: {e}"))?;
    let body = if extracted.trim().is_empty() {
        "(Could not extract readable content from page)".to_string()
    } else {
        extracted
    };

    Ok(json!({
        "output": format!("<untrusted_web_content url=\"{raw_url}\">\n{body}\n</untrusted_web_content>")
    }))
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
