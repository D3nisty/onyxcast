//! Which web pages may connect. A browser lets any website open a
//! WebSocket to 127.0.0.1 or the local network, and sends the page's
//! origin; remotes that aren't web pages send none.

use std::net::IpAddr;

/// Whether a connection from `origin` to `host` (the request's headers)
/// may go on.
///
/// Pages of this PC may: `localhost`, a loopback address, a local file.
/// So may an origin that names the very address the client connects to:
/// phone apps made with React Native send that one, and a website can't,
/// unless it is served from this PC.
pub(crate) fn allowed(origin: Option<&str>, host: Option<&str>) -> bool {
    let Some(origin) = origin.map(str::trim) else {
        return true;
    };
    let Some((scheme, rest)) = origin.split_once("://") else {
        // "null" too: a sandboxed frame of any website sends it.
        return false;
    };
    if rest.is_empty() {
        return scheme.eq_ignore_ascii_case("file");
    }
    let Some(from) = host_name(rest) else {
        return false;
    };
    if from == "localhost" || from.ends_with(".localhost") {
        return true;
    }
    match from.parse::<IpAddr>() {
        // Only for an address: a name could be a website's that points at
        // this PC (DNS rebinding).
        Ok(ip) => ip.is_loopback() || host.and_then(host_name).is_some_and(|to| to == from),
        Err(_) => false,
    }
}

/// The host of `host:port` or `[::1]:port`, in lower case.
fn host_name(authority: &str) -> Option<String> {
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split_once(']')?.0,
        None => authority.split(':').next()?,
    };
    // No path, no user: `localhost@evil.example`.
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':');
    (!host.is_empty() && host.chars().all(plain) && authority.chars().all(|c| !"/@?#".contains(c)))
        .then(|| host.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_pages_and_apps_may_connect() {
        let ok = |origin| allowed(origin, Some("127.0.0.1:4455"));
        assert!(ok(None), "not a browser");
        for origin in [
            "http://localhost",
            "http://localhost:8080",
            "https://LOCALHOST:5173",
            "http://app.localhost",
            "capacitor://localhost",
            "http://127.0.0.1:3000",
            "http://[::1]:3000",
            "file://",
        ] {
            assert!(ok(Some(origin)), "{origin}");
        }
        // React Native: the address the app connects to.
        assert!(allowed(
            Some("http://192.168.1.20:4455"),
            Some("192.168.1.20:4455")
        ));
    }

    #[test]
    fn websites_may_not() {
        let ok = |origin| allowed(Some(origin), Some("127.0.0.1:4455"));
        for origin in [
            "https://evil.example",
            "http://localhost.evil.example",
            "http://127.0.0.1.evil.example",
            "http://localhost@evil.example",
            "http://evil.example/localhost",
            "http://192.168.1.99",
            "null",
            "",
            "file://evil.example",
            "chrome-extension://abcdef",
        ] {
            assert!(!ok(origin), "{origin}");
        }
        // A website's name that points at this PC.
        assert!(!allowed(
            Some("http://rebind.example:4455"),
            Some("rebind.example:4455")
        ));
    }
}
