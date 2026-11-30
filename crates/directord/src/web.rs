//! The web, for the tools that reach it: `web_fetch` reads a page, and `web_search` asks Tavily.
//! This is the only module that fetches pages or calls Tavily.
//!
//! A fetch runs on the server, which shares its network with other services and reaches the
//! account's machines over Tailscale, so it is guarded against request forgery
//! (`plans/robust-tools.md`, §3):
//! - only `http` and `https`;
//! - only public addresses (`public`). A name's are checked as the connection is made, after
//!   DNS (`Guarded`), so a name that answers differently the second time can't slip past; an
//!   address written in the URL skips DNS, so it is checked before the request and at every
//!   redirect (`check_url`);
//! - at most `MAX_REDIRECTS` redirects, each checked the same way;
//! - no proxy, `FETCH_TIMEOUT` in all, and at most `MAX_PAGE_BYTES` read.

use std::error::Error;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, Response, Url, header, redirect};
use serde::Deserialize;
use serde_json::json;

use crate::capped::{self, Over};
use crate::secret::Secret;

/// Most redirects a fetch follows.
pub const MAX_REDIRECTS: usize = 5;
/// How long a fetch may take, from connecting to the body's last byte, redirects included.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Most bytes of a page read; the rest is left unread, and the result says so.
pub const MAX_PAGE_BYTES: usize = 5 << 20;
/// Most characters of a page one `web_fetch` returns, and its default.
pub const MAX_FETCH_CHARS: usize = 20_000;

const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (compatible; Director/",
    env!("CARGO_PKG_VERSION"),
    "; web_fetch)"
);
/// What a fetch asks for: the kinds it returns, HTML first.
const ACCEPT: &str = "text/html, application/xhtml+xml, text/markdown, text/plain, \
                      application/json, application/xml;q=0.9, */*;q=0.1";

/// Tavily's search API (`web_search`).
pub const TAVILY_BASE: &str = "https://api.tavily.com";
/// What one basic search costs at Tavily's pay-as-you-go price: one credit, $0.008. The first
/// 1,000 credits a month are free, which nothing here can see, so every search is priced.
pub const SEARCH_COST_NANOS: i64 = 8_000_000;
/// Most results a search returns, and its default.
pub const MAX_RESULTS: u32 = 10;
pub const DEFAULT_RESULTS: u32 = 5;
/// Longest snippet of a result shown, in characters.
const SNIPPET_CHARS: usize = 500;

/// A `web_search` call's query, checked (`tools::SearchArguments`).
#[derive(Debug, PartialEq, Eq)]
pub struct Query {
    pub query: String,
    /// 1 to `MAX_RESULTS`.
    pub max_results: u32,
    /// `day`, `week`, `month` or `year`: only results that recent.
    pub recent: Option<String>,
    /// Only results from these domains.
    pub domains: Vec<String>,
}

/// One search result.
#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct Hit {
    pub title: String,
    pub url: String,
    /// Tavily's snippet of the page.
    pub content: String,
    /// When the page was published, when Tavily knows.
    #[serde(default)]
    pub published_date: Option<String>,
}

#[derive(Deserialize)]
struct Found {
    results: Vec<Hit>,
}

/// Whether `ip` is on the public internet: not loopback, private, link-local (which holds cloud
/// metadata services), CGNAT (`100.64.0.0/10`, which Tailscale uses), unique-local, multicast,
/// unspecified or reserved, and for an IPv6 address that carries an IPv4 one, not that either.
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    let reserved = a == 0 // "this network", 0.0.0.0 among it
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || (a == 100 && (64..128).contains(&b))
        || ip.is_multicast()
        || a >= 240; // reserved, and the broadcast address
    !reserved
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(carried) = carried_v4(ip) {
        return public_v4(carried);
    }
    let [first, second, third, ..] = ip.segments();
    let reserved = ip.is_unspecified()
        || ip.is_loopback()
        // NAT64's local-use prefix, 64:ff9b:1::/48, where the network picks where the IPv4
        // address sits
        || (first, second, third) == (0x64, 0xff9b, 1)
        // Teredo, 2001::/32, which tunnels to an address it hides
        || (first, second) == (0x2001, 0)
        || (first & 0xfe00) == 0xfc00 // unique local, fc00::/7
        || (first & 0xffc0) == 0xfe80 // link local, fe80::/10
        || (first & 0xffc0) == 0xfec0 // site local, fec0::/10, deprecated but routed by some
        || ip.is_multicast();
    !reserved
}

/// The IPv4 address an IPv6 one reaches: mapped (`::ffff:a.b.c.d`), compatible (`::a.b.c.d`,
/// deprecated, but some stacks still route it; `::` and `::1` aren't), behind NAT64's well-known
/// prefix (`64:ff9b::/96`), or in 6to4 (`2002::/16`).
fn carried_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return Some(mapped);
    }
    let v4 = |high: u16, low: u16| Ipv4Addr::from((u32::from(high) << 16) | u32::from(low));
    match ip.segments() {
        [0, 0, 0, 0, 0, 0, 0, 0 | 1] => None,
        [0, 0, 0, 0, 0, 0, high, low] => Some(v4(high, low)),
        [0x64, 0xff9b, 0, 0, 0, 0, high, low] => Some(v4(high, low)),
        [0x2002, high, low, ..] => Some(v4(high, low)),
        _ => None,
    }
}

/// Why a fetch didn't return a page, for the model.
#[derive(Debug, PartialEq, Eq)]
pub enum WebError {
    /// The URL, or one it redirected to, isn't one a fetch may reach.
    Refused(String),
    /// No complete answer: unreachable, a timeout, a TLS failure.
    Failed(String),
    /// The server answered with an error status.
    Status(u16),
    /// The page isn't text: its media type.
    NotText(String),
}

impl fmt::Display for WebError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WebError::Refused(why) => write!(f, "refused: {why}"),
            WebError::Failed(why) => write!(f, "the fetch failed: {why}"),
            WebError::Status(status) => write!(f, "the server answered {status}"),
            WebError::NotText(media) => write!(
                f,
                "the page is {media}, not text: web_fetch reads HTML, text, Markdown, JSON and XML"
            ),
        }
    }
}

/// The guard's refusal, from inside reqwest (the resolver or the redirect policy), found again
/// in the error's sources (`failure`).
#[derive(Debug)]
struct Guard(String);

impl fmt::Display for Guard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for Guard {}

/// A page as `web_fetch` returns it.
#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    /// Where it was read from, after redirects.
    pub url: Url,
    /// HTML as Markdown; text, Markdown, JSON and XML as they came.
    pub text: String,
    /// Over `MAX_PAGE_BYTES`: only that much was read.
    pub cut: bool,
}

/// Fetches pages, behind the guard.
pub struct Web {
    fetcher: Client,
    /// For Tavily, which needs no guard: its address is fixed. Redirects aren't followed, so the
    /// key goes nowhere else.
    searcher: Client,
    /// `TAVILY_BASE`, except in tests.
    tavily: Url,
    /// Loopback addresses pass the guard, for a test's local server; never outside tests.
    allow_loopback: bool,
    /// `FETCH_TIMEOUT`, except in tests.
    timeout: Duration,
}

impl Web {
    /// Panics if the TLS stack can't initialize, which is a broken installation.
    pub fn new() -> Self {
        Self::build(false, FETCH_TIMEOUT)
    }

    /// A `Web` whose guard lets loopback addresses through, and nothing else it refuses, and whose
    /// fetches take at most `timeout`.
    #[cfg(test)]
    pub fn allowing_loopback(timeout: Duration) -> Self {
        Self::build(true, timeout)
    }

    /// The same, searching with the Tavily at `base`: a test's fake.
    #[cfg(test)]
    pub fn with_tavily(mut self, base: Url) -> Self {
        self.tavily = base;
        self
    }

    fn build(allow_loopback: bool, timeout: Duration) -> Self {
        let redirects = redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > MAX_REDIRECTS {
                let why = format!("it redirected more than {MAX_REDIRECTS} times");
                return attempt.error(Guard(why));
            }
            match check_url(attempt.url(), allow_loopback) {
                Ok(()) => attempt.follow(),
                Err(why) => attempt.error(Guard(format!("it redirected to {why}"))),
            }
        });
        let fetcher = Client::builder()
            .no_proxy()
            .timeout(timeout)
            .dns_resolver(Guarded { allow_loopback })
            .redirect(redirects)
            .user_agent(USER_AGENT)
            .build()
            .expect("the HTTP client's TLS stack failed to initialize");
        let searcher = Client::builder()
            .no_proxy()
            .timeout(timeout)
            .redirect(redirect::Policy::none())
            .user_agent(USER_AGENT)
            .build()
            .expect("the HTTP client's TLS stack failed to initialize");
        Self {
            fetcher,
            searcher,
            tavily: Url::parse(TAVILY_BASE).expect("Tavily's address parses"),
            allow_loopback,
            timeout,
        }
    }

    /// Reads the page at `url`, behind the guard: HTML as Markdown, other text as it came.
    pub async fn fetch(&self, url: &Url) -> Result<Page, WebError> {
        check_url(url, self.allow_loopback).map_err(WebError::Refused)?;
        let mut response = self
            .fetcher
            .get(url.clone())
            .header(header::ACCEPT, ACCEPT)
            .send()
            .await
            .map_err(|err| failure(err, self.timeout))?;
        let status = response.status();
        if !status.is_success() {
            return Err(WebError::Status(status.as_u16()));
        }
        let media = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();
        let html = match kind(&media) {
            Some(html) => html,
            None => return Err(WebError::NotText(media)),
        };
        let url = response.url().clone();
        let (bytes, cut) = read_capped(&mut response)
            .await
            .map_err(|err| failure(err, self.timeout))?;
        // A NUL early on is a binary file served as text.
        if bytes.iter().take(1_024).any(|&byte| byte == 0) {
            return Err(WebError::NotText(format!("{media} holding binary data")));
        }
        // Decoded as UTF-8, a bad byte as U+FFFD: no other charset is read.
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let text = match html {
            // Parsing a page of megabytes takes a while: off the async threads.
            true => tokio::task::spawn_blocking(move || markdown(&text))
                .await
                .expect("converting HTML panicked")?,
            false => text,
        };
        Ok(Page { url, text, cut })
    }
}

impl Web {
    /// Searches with Tavily, with `key`: a basic search, which costs one credit.
    pub async fn search(&self, key: &Secret, query: &Query) -> Result<Vec<Hit>, WebError> {
        let mut body = json!({
            "query": query.query,
            "max_results": query.max_results,
            "search_depth": "basic",
        });
        if let Some(recent) = &query.recent {
            body["time_range"] = json!(recent);
        }
        if !query.domains.is_empty() {
            body["include_domains"] = json!(query.domains);
        }
        let mut bearer = header::HeaderValue::from_str(&format!("Bearer {}", key.expose()))
            .map_err(|_| {
                WebError::Failed("the Tavily key holds characters a header can't".into())
            })?;
        bearer.set_sensitive(true);
        let url = self.tavily.join("search").expect("a path joins");
        let mut response = self
            .searcher
            .post(url)
            .header(header::AUTHORIZATION, bearer)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|err| failure(err.without_url(), self.timeout))?;
        let status = response.status();
        let (bytes, _) = read_capped(&mut response)
            .await
            .map_err(|err| failure(err.without_url(), self.timeout))?;
        if !status.is_success() {
            // Tavily's errors say why as `{"detail": {"error": "…"}}`.
            let detail = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|body| Some(body["detail"]["error"].as_str()?.to_owned()))
                .unwrap_or_default();
            return Err(WebError::Failed(format!(
                "Tavily answered {status}{}{detail}",
                if detail.is_empty() { "" } else { ": " }
            )));
        }
        let found: Found = serde_json::from_slice(&bytes)
            .map_err(|err| WebError::Failed(format!("Tavily's answer couldn't be read: {err}")))?;
        Ok(found.results)
    }
}

/// What `web_search` answers for `hits`: each one's title, URL, date when known, and snippet.
pub fn search_result(query: &Query, hits: &[Hit]) -> String {
    if hits.is_empty() {
        return format!("No results for {:?}.", query.query);
    }
    let mut result = String::new();
    for (i, hit) in hits.iter().enumerate() {
        if i > 0 {
            result.push_str("\n\n");
        }
        let snippet: String = hit.content.chars().take(SNIPPET_CHARS).collect();
        let more = if hit.content.chars().count() > SNIPPET_CHARS {
            "…"
        } else {
            ""
        };
        result.push_str(&format!("{}. {}\n{}", i + 1, hit.title.trim(), hit.url));
        if let Some(date) = &hit.published_date {
            result.push_str(&format!(" ({date})"));
        }
        result.push_str(&format!("\n{}{more}", snippet.trim()));
    }
    result.push_str("\n\nRead a result in full with web_fetch.");
    result
}

/// `html` as Markdown, without what a page runs or draws rather than says.
fn markdown(html: &str) -> Result<String, WebError> {
    if nesting(html) > MAX_NESTING {
        return Err(WebError::Failed(format!(
            "the page nests its tags over {MAX_NESTING} deep, too deep to read"
        )));
    }
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec!["script", "style", "noscript", "template", "svg"])
        .build();
    let tree = converter
        .html_to_tree(html)
        .map_err(|err| WebError::Failed(format!("the HTML couldn't be read: {err}")))?;
    flatten_past(&tree, MAX_DEPTH);
    Ok(converter.tree_to_markdown(&tree))
}

/// The deepest a page may nest its elements, as `nesting` counts them, to be parsed at all.
/// html5ever looks through the open elements at each tag, so a page n tags deep costs about n²
/// steps: 100,000 deep took 14 s of a CPU, and a fetch's 5 MB could hold one for half an hour.
/// Pages nest far less.
const MAX_NESTING: usize = 512;

/// Elements with no end tag.
const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];
/// Elements whose end tag may be left out: the next one, or their parent's end, closes them.
const OPTIONAL_END: &[&str] = &[
    "body", "caption", "colgroup", "dd", "dt", "head", "html", "li", "optgroup", "option", "p",
    "rb", "rp", "rt", "rtc", "tbody", "td", "tfoot", "th", "thead", "tr",
];
/// Elements whose content is text, not tags.
const RAW_TEXT: &[&str] = &[
    "iframe", "noembed", "noframes", "script", "style", "textarea", "title", "xmp",
];

/// How deep `html` nests its elements, read from its tags alone, in one pass: a start tag adds
/// one and an end tag takes one away, except for `VOID` and `OPTIONAL_END` elements, tags that
/// close themselves (`<path/>`), comments, and what `RAW_TEXT` elements hold. Tags left open
/// count, which only a broken page leaves.
fn nesting(html: &str) -> usize {
    let lower = html.to_ascii_lowercase();
    let (mut at, mut depth, mut deepest) = (0, 0usize, 0);
    while let Some(found) = lower[at..].find('<') {
        let start = at + found + 1;
        let rest = &lower[start..];
        if let Some(comment) = rest.strip_prefix("!--") {
            at = start + 3 + comment.find("-->").map_or(comment.len(), |end| end + 3);
            continue;
        }
        let closing = rest.starts_with('/');
        let name_at = start + usize::from(closing);
        let name_len = lower[name_at..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == ':'))
            .unwrap_or(lower.len() - name_at);
        let Some(end) = lower[name_at..].find('>').map(|end| name_at + end) else {
            break;
        };
        at = end + 1;
        if name_len == 0 {
            // `<!doctype>`, `<?xml>`, or a `<` in text.
            continue;
        }
        let name = &lower[name_at..name_at + name_len];
        if VOID.contains(&name) || OPTIONAL_END.contains(&name) {
            continue;
        }
        if closing {
            depth = depth.saturating_sub(1);
        } else if RAW_TEXT.contains(&name) {
            let close = format!("</{name}");
            at = lower[at..]
                .find(&close)
                .map_or(lower.len(), |found| at + found);
        } else if !lower[..end].ends_with('/') {
            depth += 1;
            deepest = deepest.max(depth);
        }
    }
    deepest
}

/// The deepest a page's elements are converted as they stand. htmd walks the tree recursively,
/// and a page a few thousand tags deep overflows a blocking thread's stack, which ends the server
/// for everyone; real pages are rarely past 50.
const MAX_DEPTH: usize = 256;

/// Below depth `most`, replaces what each node holds with its leaves (text, images, line breaks),
/// in order: the words stay, the structure past that depth goes. Iterative, so a tree of any depth
/// is safe to walk here.
fn flatten_past(root: &std::rc::Rc<htmd::Node>, most: usize) {
    use std::rc::Rc;

    let mut stack = vec![(Rc::clone(root), 0)];
    while let Some((node, depth)) = stack.pop() {
        if depth < most {
            for child in node.children.borrow().iter() {
                stack.push((Rc::clone(child), depth + 1));
            }
            continue;
        }
        let mut leaves = Vec::new();
        let mut pending: Vec<Rc<htmd::Node>> = node.children.take();
        pending.reverse();
        while let Some(next) = pending.pop() {
            let children = next.children.take();
            if children.is_empty() {
                next.parent.set(Some(Rc::downgrade(&node)));
                leaves.push(next);
            } else {
                pending.extend(children.into_iter().rev());
            }
        }
        *node.children.borrow_mut() = leaves;
    }
}

/// Whether media type `media` (lowercase, no parameters) is HTML (`Some(true)`), other text
/// (`Some(false)`), or neither. A page that names no type is taken as text.
fn kind(media: &str) -> Option<bool> {
    match media {
        "text/html" | "application/xhtml+xml" => Some(true),
        "" | "application/json" | "application/xml" => Some(false),
        _ if media.starts_with("text/") => Some(false),
        _ if media.ends_with("+json") || media.ends_with("+xml") => Some(false),
        _ => None,
    }
}

/// The body of `response`, up to `MAX_PAGE_BYTES`, and whether there was more.
async fn read_capped(response: &mut Response) -> Result<(Vec<u8>, bool), reqwest::Error> {
    capped::read_capped(response, MAX_PAGE_BYTES, Over::Truncate).await
}

/// A failed request as the model is told it: the guard's refusal, if that is what stopped it.
/// `timeout`: the client's.
fn failure(err: reqwest::Error, timeout: Duration) -> WebError {
    let mut source: Option<&(dyn Error + 'static)> = Some(&err);
    while let Some(cause) = source {
        if let Some(guard) = cause.downcast_ref::<Guard>() {
            return WebError::Refused(guard.0.clone());
        }
        source = cause.source();
    }
    match err.is_timeout() {
        true => WebError::Failed(format!(
            "no complete answer within {} seconds",
            timeout.as_secs()
        )),
        false => WebError::Failed(err.to_string()),
    }
}

/// A client for URLs a user gave the server, held to the same guard as `web_fetch`: no proxy, no
/// redirects, and names resolved only to public addresses (loopback too, in a test that allows
/// it). Check each URL with `check_url` too, for a host written as an address.
pub fn guarded_client(timeout: Duration, allow_loopback: bool) -> Client {
    Client::builder()
        .no_proxy()
        .timeout(timeout)
        .dns_resolver(Guarded { allow_loopback })
        .redirect(redirect::Policy::none())
        .user_agent(USER_AGENT)
        .build()
        .expect("the HTTP client's TLS stack failed to initialize")
}

/// Whether `ip` passes the guard: public, or loopback in a test that allows it.
fn allowed(ip: IpAddr, allow_loopback: bool) -> bool {
    public(ip) || (allow_loopback && ip.is_loopback())
}

/// Why `url` can't be fetched, if it can't: a scheme other than http or https, no host, or a host
/// written as an address that isn't public. A name passes here; its addresses are checked when it
/// is resolved (`Guarded`).
pub fn check_url(url: &Url, allow_loopback: bool) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "only http and https URLs can be fetched, not {}",
            url.scheme()
        ));
    }
    let Some(host) = url.host_str() else {
        return Err("a URL with no host".to_owned());
    };
    let address = host.trim_start_matches('[').trim_end_matches(']');
    match address.parse::<IpAddr>() {
        Ok(ip) if !allowed(ip, allow_loopback) => Err(format!("{ip}, which isn't public")),
        _ => Ok(()),
    }
}

/// The fetcher's resolver: the system's, keeping only the addresses that pass the guard, and
/// refusing a name that has none.
struct Guarded {
    allow_loopback: bool,
}

impl Resolve for Guarded {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let allow_loopback = self.allow_loopback;
        Box::pin(async move {
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let passing: Vec<SocketAddr> = found
                .into_iter()
                .filter(|address| allowed(address.ip(), allow_loopback))
                .collect();
            if passing.is_empty() {
                let why = format!("{host} has no public address");
                return Err(Box::new(Guard(why)) as Box<dyn Error + Send + Sync>);
            }
            Ok(Box::new(passing.into_iter()) as Addrs)
        })
    }
}

/// The forms of a URL that count as the same one where `web_fetch` looks for it
/// (`chat_store::url_seen`): as the model `written` it and as parsed (`url`), each without its
/// fragment, also without its scheme, and also without a trailing slash. None of them adds
/// anything to what was written, so a URL the model put data into is never among them.
pub fn url_forms(written: &str, url: &Url) -> Vec<String> {
    let written = written
        .split('#')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let mut parsed = url.clone();
    parsed.set_fragment(None);
    let mut forms = Vec::new();
    for form in [written, parsed.to_string()] {
        let bare = form
            .strip_prefix("https://")
            .or_else(|| form.strip_prefix("http://"))
            .map(str::to_owned);
        for form in [Some(form.clone()), bare].into_iter().flatten() {
            if let Some(trimmed) = form.strip_suffix('/') {
                forms.push(trimmed.to_owned());
            }
            forms.push(form);
        }
    }
    forms.retain(|form| !form.is_empty());
    forms.sort();
    forms.dedup();
    forms
}

/// What `web_fetch` answers for `page`: where it was read from, then its text from character
/// `offset`, at most `max_chars`, and how to read on. `Err` when `offset` is past its end.
pub fn page_result(page: &Page, offset: usize, max_chars: usize) -> Result<String, String> {
    let total = page.text.chars().count();
    if offset > 0 && offset >= total {
        return Err(format!(
            "offset {offset} is past the page's end: it is {total} characters"
        ));
    }
    let shown: String = page.text.chars().skip(offset).take(max_chars).collect();
    let end = offset + shown.chars().count();
    let mut result = format!("{}\n\n{shown}", page.url);
    if end < total {
        result.push_str(&format!(
            "\n\n[Characters {offset} to {end} of {total}. Read on with offset {end}.]"
        ));
    }
    if page.cut {
        result.push_str(&format!(
            "\n\n[The page is over {} MB: only its first {} MB were read.]",
            MAX_PAGE_BYTES >> 20,
            MAX_PAGE_BYTES >> 20
        ));
    }
    Ok(result)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::SocketAddr;

    use axum::Router;
    use axum::http::{StatusCode, header as headers};
    use axum::response::{Html, IntoResponse, Redirect};
    use axum::routing::get;

    use super::*;

    /// Serves `router` on a loopback port of its own until the test ends.
    pub(crate) async fn serve(router: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        address
    }

    /// A site with a page of each kind a fetch meets.
    pub(crate) async fn site() -> SocketAddr {
        let page = "<html><head><title>T</title><script>steal()</script><style>p{}</style></head>\
                    <body><h1>Hello</h1><p>World, <a href=\"/next\">next</a>.</p></body></html>";
        serve(
            Router::new()
                .route("/page", get(move || async move { Html(page) }))
                .route("/text", get(|| async { "plain text" }))
                .route(
                    "/pdf",
                    get(|| async { ([(headers::CONTENT_TYPE, "application/pdf")], "%PDF-1.4") }),
                )
                .route("/big", get(|| async { "a".repeat(MAX_PAGE_BYTES + 1_000) }))
                .route(
                    "/slow",
                    get(|| async {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        "late"
                    }),
                )
                .route(
                    "/missing",
                    get(|| async { StatusCode::NOT_FOUND.into_response() }),
                )
                .route(
                    "/to-private",
                    get(|| async { Redirect::temporary("http://10.1.2.3/") }),
                )
                .route("/to-page", get(|| async { Redirect::temporary("/page") }))
                .route(
                    "/hop/{n}",
                    get(
                        |axum::extract::Path(n): axum::extract::Path<u32>| async move {
                            Redirect::temporary(&format!("/hop/{}", n + 1))
                        },
                    ),
                ),
        )
        .await
    }

    /// A fake Tavily: a search with key `tvly-test` finds two pages, echoing the query in the
    /// first's title; any other key is refused as Tavily refuses one.
    pub(crate) async fn tavily() -> Url {
        let search = |headers: axum::http::HeaderMap, body: String| async move {
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            if headers
                .get(headers::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                != Some("Bearer tvly-test")
            {
                let detail = serde_json::json!({ "detail": { "error": "Unauthorized: missing or invalid API key." } });
                return (StatusCode::UNAUTHORIZED, detail.to_string()).into_response();
            }
            assert_eq!(body["search_depth"], "basic");
            let found = serde_json::json!({
                "query": body["query"],
                "results": [
                    { "title": format!("About {}", body["query"].as_str().unwrap()),
                      "url": "https://example.com/a", "content": "The first page.",
                      "score": 0.9, "published_date": "2026-10-19" },
                    { "title": "Another", "url": "https://example.org/b",
                      "content": "x".repeat(600), "score": 0.5 }
                ],
                "response_time": 0.5
            });
            (
                [(headers::CONTENT_TYPE, "application/json")],
                found.to_string(),
            )
                .into_response()
        };
        let address = serve(Router::new().route("/search", axum::routing::post(search))).await;
        Url::parse(&format!("http://{address}/")).unwrap()
    }

    fn url(address: SocketAddr, path: &str) -> Url {
        Url::parse(&format!("http://{address}{path}")).unwrap()
    }

    /// Nesting is read from the tags: what doesn't nest, or isn't a tag, doesn't count.
    #[test]
    fn nesting_counts_the_elements_that_hold_others() {
        for (html, depth) in [
            ("<div><div><span>x</span></div></div>", 3),
            ("<div><p>a<p>b<p>c</div>", 1),
            ("<ul><li>a<li>b<li>c</ul>", 1),
            ("<div><br><img src=x><hr/><svg><path d='z'/></svg></div>", 2),
            (
                "<script>if (a<b) { x = '<div><div><div>'; }</script><b>x</b>",
                1,
            ),
            ("<!-- <div><div> --><!DOCTYPE html><i>x</i>", 1),
            ("<DIV><Div></div></DIV>", 2),
            ("1 < 2 and <3", 0),
        ] {
            assert_eq!(nesting(html), depth, "{html}");
        }
        assert_eq!(nesting(&"<div>".repeat(1_000_000)), 1_000_000);
    }

    /// A page of nested tags as big as a fetch reads is refused before it is parsed, at once and
    /// on the stack a blocking task gets (2 MB). 4,000 `div`s deep overflowed that stack before,
    /// which ends the server for everyone, and a million took half an hour of a CPU to parse.
    #[test]
    fn deeply_nested_html_is_refused_before_it_is_parsed() {
        for tag in [
            "<div>",
            "<b>",
            "<ul><li>",
            "<blockquote>",
            "<table><tr><td>",
        ] {
            let page = tag.repeat(MAX_PAGE_BYTES / tag.len());
            let started = std::time::Instant::now();
            let converted = std::thread::Builder::new()
                .stack_size(2 << 20)
                .spawn(move || markdown(&page))
                .unwrap()
                .join()
                .expect("converting didn't panic");
            let why = converted.unwrap_err().to_string();
            assert!(why.contains("too deep to read"), "{tag}: {why}");
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "{tag}"
            );
        }
        // Under the limit, nothing changes.
        assert_eq!(
            markdown("<div><p>One <b>two</b></p><ul><li>three</li></ul></div>").unwrap(),
            "One **two**\n\n*   three"
        );
    }

    /// Past the depth htmd converts as it stands, the words stay and the structure goes.
    #[test]
    fn a_tree_past_its_depth_keeps_its_words_in_order() {
        let converter = htmd::HtmlToMarkdown::new();
        let tree = converter
            .html_to_tree("<div><div><div><p>one <b>two</b></p><p>three</p></div></div></div>")
            .unwrap();
        flatten_past(&tree, 4);
        let text = converter.tree_to_markdown(&tree);
        assert!(text.contains("one two"), "{text}");
        assert!(text.contains("three"), "{text}");
        assert!(!text.contains("**"), "{text}");
    }

    #[test]
    fn only_public_addresses_pass_the_guard() {
        let refused = [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.100.100.100",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "::1",
            "::",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a01:203",
            "2002:7f00:1::",
            // IPv4-compatible, the local-use NAT64 prefix, and Teredo.
            "::127.0.0.1",
            "::10.0.0.1",
            "64:ff9b:1::a00:1",
            "64:ff9b:1:ffff::7f00:1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
        ];
        for ip in refused {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        let passing = [
            "1.1.1.1",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.1",
            "2606:4700::1111",
            "::ffff:1.1.1.1",
        ];
        for ip in passing {
            assert!(public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn a_url_must_be_http_or_https_and_an_address_in_it_public() {
        let check = |url: &str| check_url(&Url::parse(url).unwrap(), false);
        assert!(check("https://example.com/a").is_ok());
        assert!(check("http://1.1.1.1/").is_ok());
        assert_eq!(
            check("file:///etc/passwd"),
            Err("only http and https URLs can be fetched, not file".to_owned())
        );
        assert_eq!(
            check("http://127.0.0.1:7787/api/health"),
            Err("127.0.0.1, which isn't public".to_owned())
        );
        assert!(check("http://[::1]/").is_err());
        assert!(check("http://[::ffff:192.168.0.1]/").is_err());
        // The URL parser reads other spellings of an address as the address.
        assert!(check("http://2130706433/").is_err());
        assert!(check("http://0x7f.1/").is_err());
    }

    #[test]
    fn a_urls_forms_add_nothing_to_what_was_written() {
        let written = "https://Example.com#top";
        let forms = url_forms(written, &Url::parse(written).unwrap());
        assert_eq!(
            forms,
            [
                "Example.com",
                "example.com",
                "example.com/",
                "https://Example.com",
                "https://example.com",
                "https://example.com/"
            ]
        );
    }

    #[test]
    fn a_result_shows_a_slice_of_the_page_and_how_to_read_on() {
        let page = Page {
            url: Url::parse("https://example.com/").unwrap(),
            text: "abcdefghij".into(),
            cut: false,
        };
        assert_eq!(
            page_result(&page, 0, 4).unwrap(),
            "https://example.com/\n\nabcd\n\n[Characters 0 to 4 of 10. Read on with offset 4.]"
        );
        assert_eq!(
            page_result(&page, 8, 4).unwrap(),
            "https://example.com/\n\nij"
        );
        assert_eq!(
            page_result(&page, 10, 4).unwrap_err(),
            "offset 10 is past the page's end: it is 10 characters"
        );
    }

    #[tokio::test]
    async fn a_search_lists_each_result_and_a_refused_key_says_why() {
        let web = Web::new().with_tavily(tavily().await);
        let query = Query {
            query: "vt100".into(),
            max_results: 5,
            recent: Some("month".into()),
            domains: vec!["crates.io".into()],
        };
        let hits = web
            .search(&Secret::for_test("tvly-test"), &query)
            .await
            .unwrap();
        let result = search_result(&query, &hits);
        assert!(
            result.starts_with(
                "1. About vt100\nhttps://example.com/a (2026-10-19)\nThe first page.\n\n\
                 2. Another\nhttps://example.org/b\nxxx"
            ),
            "{result}"
        );
        assert!(result.ends_with("x…\n\nRead a result in full with web_fetch."));
        assert_eq!(
            web.search(&Secret::for_test("tvly-wrong"), &query).await,
            Err(WebError::Failed(
                "Tavily answered 401 Unauthorized: Unauthorized: missing or invalid API key."
                    .into()
            ))
        );
    }

    #[tokio::test]
    async fn a_page_comes_back_as_markdown_and_other_text_as_it_came() {
        let site = site().await;
        let web = Web::allowing_loopback(FETCH_TIMEOUT);
        let page = web.fetch(&url(site, "/page")).await.unwrap();
        assert_eq!(page.url, url(site, "/page"));
        assert!(page.text.contains("# Hello"), "{}", page.text);
        assert!(page.text.contains("World, [next](/next)."), "{}", page.text);
        assert!(!page.text.contains("steal") && !page.text.contains("p{}"));
        assert_eq!(
            web.fetch(&url(site, "/text")).await.unwrap().text,
            "plain text"
        );
        // Followed to where it went.
        assert_eq!(
            web.fetch(&url(site, "/to-page")).await.unwrap().url,
            url(site, "/page")
        );
        assert_eq!(
            web.fetch(&url(site, "/pdf")).await,
            Err(WebError::NotText("application/pdf".into()))
        );
        assert_eq!(
            web.fetch(&url(site, "/missing")).await,
            Err(WebError::Status(404))
        );
    }

    #[tokio::test]
    async fn a_fetch_reads_at_most_5_mb_within_its_time() {
        let site = site().await;
        let big = Web::allowing_loopback(FETCH_TIMEOUT)
            .fetch(&url(site, "/big"))
            .await
            .unwrap();
        assert!(big.cut);
        assert_eq!(big.text.len(), MAX_PAGE_BYTES);
        let started = std::time::Instant::now();
        let slow = Web::allowing_loopback(Duration::from_secs(1))
            .fetch(&url(site, "/slow"))
            .await;
        assert_eq!(
            slow,
            Err(WebError::Failed(
                "no complete answer within 1 seconds".into()
            ))
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn the_guard_refuses_loopback_names_and_redirects_it_would_refuse() {
        let site = site().await;
        let web = Web::new();
        let port = site.port();
        let local = Url::parse(&format!("http://localhost:{port}/text")).unwrap();
        assert_eq!(
            web.fetch(&local).await,
            Err(WebError::Refused("localhost has no public address".into()))
        );
        assert_eq!(
            web.fetch(&url(site, "/text")).await,
            Err(WebError::Refused("127.0.0.1, which isn't public".into()))
        );
        // Loopback allowed, as a test needs: a redirect still can't reach a private address, nor
        // go on more than 5 times.
        let testing = Web::allowing_loopback(FETCH_TIMEOUT);
        assert_eq!(
            testing.fetch(&url(site, "/to-private")).await,
            Err(WebError::Refused(
                "it redirected to 10.1.2.3, which isn't public".into()
            ))
        );
        assert_eq!(
            testing.fetch(&url(site, "/hop/0")).await,
            Err(WebError::Refused("it redirected more than 5 times".into()))
        );
    }
}
