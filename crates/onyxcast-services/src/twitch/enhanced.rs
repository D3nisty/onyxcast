//! Asks Twitch in which qualities to stream (Enhanced Broadcasting,
//! `docs/concept.md` §5.31). The question and the answer are
//! `onyxcast-core`'s business; both hold a stream key, so nothing of them
//! may end up in a log or an error text.

use std::time::Duration;

use onyxcast_i18n::tr;

use crate::net::{agent, no_answer};

const SERVICE: &str = "https://ingest.twitch.tv";
const PATH: &str = "/api/v3/GetClientConfiguration";

/// The user waits to go live meanwhile.
const TIMEOUT: Duration = Duration::from_secs(6);

/// Far more than an answer needs.
const MAX_ANSWER: u64 = 1024 * 1024;

/// Sends the question (JSON) and returns the answer, or why there is none.
/// Blocks for some seconds at worst.
pub fn ask_for_qualities(question: String) -> Result<String, String> {
    #[cfg(debug_assertions)]
    if let Some(mock) = super::mock::ingests() {
        // Never the real one in a test.
        return ask(&crate::net::local_agent(), &mock?, &question);
    }
    ask(&agent(), SERVICE, &question)
}

fn ask(agent: &ureq::Agent, base: &str, question: &str) -> Result<String, String> {
    let mut response = agent
        .post(format!("{base}{PATH}"))
        .config()
        .timeout_global(Some(TIMEOUT))
        // The key goes to Twitch and nowhere else.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build()
        .header("Content-Type", "application/json")
        .send(question)
        .map_err(|e| no_answer(&e))?;
    let status = response.status();
    if !status.is_success() {
        return Err(tr!(
            "Twitch's answer is an error (HTTP {0})",
            status.as_u16()
        ));
    }
    (response.body_mut().with_config().limit(MAX_ANSWER))
        .read_to_string()
        .map_err(|e| no_answer(&e))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// A server that answers one request with `answer`; returns its address
    /// and what it got.
    fn server(answer: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            while !got.ends_with(b"}") {
                let mut part = [0; 1024];
                let n = stream.read(&mut part).unwrap();
                got.extend_from_slice(&part[..n]);
            }
            stream.write_all(answer.as_bytes()).unwrap();
            String::from_utf8(got).unwrap()
        });
        (base, thread)
    }

    #[test]
    fn posts_the_question() {
        let (base, thread) = server(
            "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"meta\":{}}",
        );
        let answer = ask(&crate::net::local_agent(), &base, "{\"service\":\"IVS\"}");
        assert_eq!(answer.as_deref(), Ok("{\"meta\":{}}"));
        let got = thread.join().unwrap().to_ascii_lowercase();
        assert!(got.starts_with("post /api/v3/getclientconfiguration http/1.1\r\n"));
        assert!(got.contains("content-type: application/json"), "{got}");
        assert!(got.ends_with("{\"service\":\"ivs\"}"), "{got}");
    }

    #[test]
    fn errors_hold_no_secrets_and_redirects_are_not_followed() {
        for answer in [
            "HTTP/1.1 500 Oh no\r\nContent-Length: 9\r\nConnection: close\r\n\r\nlive_1_xy",
            "HTTP/1.1 307 There\r\nLocation: http://127.0.0.1:9/live_1_xy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ] {
            let (base, thread) = server(answer);
            let error = ask(&crate::net::local_agent(), &base, "{\"key\":\"live_1_xy\"}");
            thread.join().unwrap();
            let error = error.unwrap_err();
            assert!(
                error.contains("HTTP") && !error.contains("live_1"),
                "{error}"
            );
        }
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", free.local_addr().unwrap());
        drop(free);
        let error = ask(&crate::net::local_agent(), &base, "{\"key\":\"live_1_xy\"}").unwrap_err();
        assert!(
            !error.contains("live_1") && !error.contains("127"),
            "{error}"
        );
    }
}
