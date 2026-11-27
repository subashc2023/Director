//! A short name for the device behind a User-Agent ("iPhone · Safari"), for the lists of logins
//! and passkeys, and whether it's a phone or a tablet (`plans/sign-in-anywhere.md`, piece 1).
//! A guess from the header alone: an iPad asking for desktop pages says it's a Mac.

/// The system, then the browser: "iPhone · Safari", "Windows · Edge", or one of them alone when
/// the other isn't one it knows. `None` when neither is.
pub fn label(user_agent: &str) -> Option<String> {
    match (system(user_agent), browser(user_agent)) {
        (Some(system), Some(browser)) => Some(format!("{system} · {browser}")),
        (Some(one), None) | (None, Some(one)) => Some(one.to_owned()),
        (None, None) => None,
    }
}

/// Whether the User-Agent is a phone's or a tablet's.
pub fn is_phone(user_agent: &str) -> bool {
    matches!(system(user_agent), Some("iPhone" | "iPad" | "Android"))
}

/// The address the proxy in front of the server saw, as text: the rightmost `X-Forwarded-For`
/// entry, where the proxy appends; entries to its left come from the client. `None` when it
/// isn't an IP address.
pub fn forwarded_address(headers: &axum::http::HeaderMap) -> Option<String> {
    let last = headers.get_all("x-forwarded-for").iter().next_back()?;
    let entry = last.to_str().ok()?.rsplit(',').next()?.trim();
    entry
        .parse::<std::net::IpAddr>()
        .ok()
        .map(|ip| ip.to_string())
}

/// The first match wins: Android's User-Agent also says Linux.
fn system(user_agent: &str) -> Option<&'static str> {
    const SYSTEMS: [(&str, &str); 7] = [
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("CrOS", "ChromeOS"),
        ("Macintosh", "Mac"),
        ("Windows", "Windows"),
        ("Linux", "Linux"),
    ];
    first_match(user_agent, &SYSTEMS)
}

/// The first match wins: Edge, Opera and Samsung's also say Chrome, and Chrome says Safari.
/// Edge says `Edg/`, `EdgA/` or `EdgiOS/`; Chrome on iOS says `CriOS/`, Firefox `FxiOS/`.
fn browser(user_agent: &str) -> Option<&'static str> {
    const BROWSERS: [(&str, &str); 8] = [
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("SamsungBrowser/", "Samsung Internet"),
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("CriOS/", "Chrome"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ];
    first_match(user_agent, &BROWSERS)
}

fn first_match(user_agent: &str, names: &[(&str, &'static str)]) -> Option<&'static str> {
    names
        .iter()
        .find(|(token, _)| user_agent.contains(token))
        .map(|(_, name)| *name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_is_the_one_the_proxy_appended() {
        let mut headers = axum::http::HeaderMap::new();
        assert_eq!(forwarded_address(&headers), None);
        headers.append(
            "x-forwarded-for",
            "198.51.100.9, 203.0.113.4".parse().unwrap(),
        );
        assert_eq!(forwarded_address(&headers).as_deref(), Some("203.0.113.4"));
        headers.append("x-forwarded-for", "2001:db8::7".parse().unwrap());
        assert_eq!(forwarded_address(&headers).as_deref(), Some("2001:db8::7"));
        headers.append("x-forwarded-for", "not an address".parse().unwrap());
        assert_eq!(forwarded_address(&headers), None);
    }

    #[test]
    fn a_user_agent_names_its_system_and_browser() {
        let cases = [
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 \
                 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
                Some("iPhone · Safari"),
                true,
            ),
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 \
                 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1",
                Some("iPhone · Chrome"),
                true,
            ),
            // A mail app's own browser says no browser.
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 \
                 (KHTML, like Gecko) Mobile/15E148",
                Some("iPhone"),
                true,
            ),
            (
                "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/131.0.0.0 Mobile Safari/537.36",
                Some("Android · Chrome"),
                true,
            ),
            (
                "Mozilla/5.0 (Linux; Android 14; SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) \
                 SamsungBrowser/26.0 Chrome/122.0.0.0 Mobile Safari/537.36",
                Some("Android · Samsung Internet"),
                true,
            ),
            (
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, \
                 like Gecko) Version/18.1 Safari/605.1.15",
                Some("Mac · Safari"),
                false,
            ),
            (
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
                Some("Windows · Edge"),
                false,
            ),
            (
                "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0",
                Some("Linux · Firefox"),
                false,
            ),
            (
                "Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/131.0.0.0 Safari/537.36",
                Some("ChromeOS · Chrome"),
                false,
            ),
            ("curl/8.7.1", None, false),
        ];
        for (user_agent, expected, phone) in cases {
            assert_eq!(label(user_agent).as_deref(), expected, "{user_agent}");
            assert_eq!(is_phone(user_agent), phone, "{user_agent}");
        }
    }
}
