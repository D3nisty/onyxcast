//! Whether there is a newer version of Onyxcast (`docs/concept.md` §8.5):
//! asks GitHub for the published releases, no login. Nothing is downloaded.
//!
//! The answer is untrusted. Only the version and the notes are taken from
//! it, the notes as plain text of a bounded length; the page to open is
//! built here from the version.

use onyxcast_i18n::tr;
use semver::Version;
use serde::Deserialize;
use serde_json::Value;

use crate::net::{agent, no_answer};

/// Where Onyxcast is published.
const REPOSITORY: &str = "D3nisty/onyxcast";
const API: &str = "https://api.github.com";

/// The newest releases to look at: enough to find a finished version
/// behind some test versions.
const RELEASES: usize = 30;
/// More than that many releases with long notes take.
const MAX_ANSWER: u64 = 5 * 1024 * 1024;
const MAX_TAG: usize = 64;
const MAX_NOTES: usize = 4000;
const MAX_NOTE_LINES: usize = 120;

/// A version newer than the running one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVersion {
    /// Like `0.3.0` or `0.3.0-beta.1`.
    pub version: String,
    /// What is new, as plain text; may be empty.
    pub notes: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    body: Option<String>,
}

/// Asks GitHub for a version newer than `current`; `None` if there is none.
/// Blocks for some seconds at worst.
pub fn newer_version(current: &str) -> Result<Option<NewVersion>, String> {
    match mock() {
        // Never GitHub in a test.
        Some(base) => ask(&base?, current),
        None => ask(API, current),
    }
}

/// The page to download `version` from; `None` if that isn't a version.
pub fn release_page(version: &str) -> Option<String> {
    let version = parse(version)?;
    Some(format!(
        "https://github.com/{REPOSITORY}/releases/tag/v{version}"
    ))
}

/// Whether `version` is newer than `than`. False if either isn't a version.
pub fn is_newer_version(version: &str, than: &str) -> bool {
    match (parse(version), parse(than)) {
        (Some(version), Some(than)) => version.cmp_precedence(&than).is_gt(),
        _ => false,
    }
}

/// The stand-in for GitHub in tests of the app (`tools/update-mock.mjs`).
/// Only in debug builds.
fn mock() -> Option<Result<String, String>> {
    #[cfg(debug_assertions)]
    {
        const ENV: &str = "ONYXCAST_UPDATE_MOCK";
        let value = std::env::var_os(ENV)?.to_string_lossy().trim().to_owned();
        (!value.is_empty()).then(|| crate::twitch::mock::loopback(ENV, &value))
    }
    #[cfg(not(debug_assertions))]
    None
}

/// Whether the app may look by itself: a debug build only asks its mock, so
/// that tests of other things stay away from GitHub.
pub fn may_look_for_versions() -> bool {
    !cfg!(debug_assertions) || mock().is_some()
}

fn ask(base: &str, current: &str) -> Result<Option<NewVersion>, String> {
    #[cfg(debug_assertions)]
    let agent = if base == API {
        agent()
    } else {
        crate::net::local_agent()
    };
    #[cfg(not(debug_assertions))]
    let agent = agent();
    let url = format!("{base}/repos/{REPOSITORY}/releases?per_page={RELEASES}");
    let mut response = (agent.get(url))
        // GitHub wants a name. Not even the version: that is nobody's business.
        .header("User-Agent", "Onyxcast")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| no_answer(&e))?;
    match response.status().as_u16() {
        200 => {}
        // Nothing published there (yet): no newer version, not a fault.
        404 => return Ok(None),
        403 | 429 => {
            return Err(tr!("GitHub takes no more questions for now; try again later").into());
        }
        status => return Err(tr!("GitHub answered with error {0}", status)),
    }
    let releases: Vec<Value> = (response.body_mut().with_config())
        .limit(MAX_ANSWER)
        .read_json()
        .map_err(|e| {
            log::info!("the list of releases can't be read: {e}");
            tr!("GitHub's answer can't be read").to_owned()
        })?;
    Ok(newest(releases, current))
}

/// The newest of `releases` if it is newer than `current`. Test versions
/// only count for somebody who runs one.
fn newest(releases: Vec<Value>, current: &str) -> Option<NewVersion> {
    let current = parse(current)?;
    (releases.into_iter())
        .filter_map(|release| serde_json::from_value::<Release>(release).ok())
        .filter(|r| !r.draft)
        .filter_map(|r| Some((parse(&r.tag_name)?, r)))
        .filter(|(version, r)| !current.pre.is_empty() || (version.pre.is_empty() && !r.prerelease))
        .filter(|(version, _)| version.cmp_precedence(&current).is_gt())
        .max_by(|(a, _), (b, _)| a.cmp_precedence(b))
        .map(|(version, release)| NewVersion {
            version: version.to_string(),
            notes: plain_notes(&release.body.unwrap_or_default()),
        })
}

/// A tag like `v0.3.0-beta.1`, or a version without the `v`.
fn parse(tag: &str) -> Option<Version> {
    if tag.len() > MAX_TAG {
        return None;
    }
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()?;
    // Our versions have none, and `release_page` couldn't be sure of it.
    version.build.is_empty().then_some(version)
}

/// `text` without anything that isn't plain writing, cut at a length one
/// still reads.
fn plain_notes(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\t', " ");
    let lines = text.trim().lines().take(MAX_NOTE_LINES);
    let kept: String = lines.collect::<Vec<_>>().join("\n");
    let mut plain: String = (kept.chars())
        .filter(|&c| c == '\n' || !(c.is_control() || is_invisible(c)))
        .take(MAX_NOTES)
        .collect();
    if plain.chars().count() == MAX_NOTES || text.trim().lines().count() > MAX_NOTE_LINES {
        plain.push('…');
    }
    plain
}

/// Marks that turn the direction of a text around or hide in it.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn found(releases: Value, current: &str) -> Option<String> {
        let Value::Array(releases) = releases else {
            panic!("a list")
        };
        newest(releases, current).map(|v| v.version)
    }

    #[test]
    fn versions_compare_as_semver() {
        for (new, old) in [
            ("0.2.0-beta.3", "0.2.0-beta.2"),
            ("0.2.0-beta.10", "0.2.0-beta.9"),
            ("0.2.0-rc.1", "0.2.0-beta.2"),
            ("0.2.0", "0.2.0-rc.1"),
            ("v0.2.1", "0.2.0"),
            ("0.10.0", "0.9.9"),
        ] {
            assert!(is_newer_version(new, old), "{new} > {old}");
            assert!(!is_newer_version(old, new), "{old} < {new}");
        }
        assert!(!is_newer_version("0.2.0", "0.2.0"));
        assert!(!is_newer_version("latest", "0.2.0"));
        assert!(!is_newer_version("0.3", "0.2.0"));
        // This build's own version is one.
        assert!(parse(env!("CARGO_PKG_VERSION")).is_some());
    }

    #[test]
    fn test_versions_only_for_testers() {
        let list = json!([
            {"tag_name": "v0.4.0", "draft": true, "body": null},
            {"tag_name": "v0.3.0-beta.1", "prerelease": true, "body": "x"},
            // Marked as a test version, whatever its number says.
            {"tag_name": "v0.2.5", "prerelease": true, "body": "x"},
            {"tag_name": "v0.2.1", "prerelease": false, "body": "x"},
            {"tag_name": "v0.2.0"},
            {"tag_name": "nightly"},
            {"name": "no tag"},
            7,
        ]);
        assert_eq!(found(list.clone(), "0.2.0").as_deref(), Some("0.2.1"));
        assert_eq!(found(list.clone(), "0.2.1"), None);
        let tester = found(list.clone(), "0.2.0-beta.2");
        assert_eq!(tester.as_deref(), Some("0.3.0-beta.1"));
        assert_eq!(found(list, "0.3.0-beta.1"), None);
        // The finished version follows its test versions.
        let list = json!([{"tag_name": "v0.2.0"}, {"tag_name": "v0.2.0-beta.9"}]);
        assert_eq!(found(list, "0.2.0-beta.2").as_deref(), Some("0.2.0"));
        assert_eq!(found(json!([]), "0.2.0"), None);
    }

    #[test]
    fn only_our_own_pages() {
        assert_eq!(
            release_page("0.3.0-beta.1").as_deref(),
            Some("https://github.com/D3nisty/onyxcast/releases/tag/v0.3.0-beta.1")
        );
        for bad in ["", "../../evil", "0.3.0/../../x", "0.3.0+x", "0.3.0 & calc"] {
            assert_eq!(release_page(bad), None, "{bad}");
        }
        assert_eq!(release_page(&format!("0.3.0-{}", "x".repeat(80))), None);
    }

    #[test]
    fn notes_are_plain_and_bounded() {
        assert_eq!(
            plain_notes("\r\n# New\r\n- a\tb\u{7}\u{202E}c\r\n"),
            "# New\n- a bc"
        );
        let long = plain_notes(&"ä".repeat(10_000));
        assert_eq!(long.chars().count(), MAX_NOTES + 1);
        assert!(long.ends_with('…'));
        assert_eq!(
            plain_notes(&"a\n".repeat(1000)).lines().count(),
            MAX_NOTE_LINES
        );
    }

    /// One request, answered with `status` and `body`; the request's text.
    fn served(status: &str, body: &str) -> (Result<Option<NewVersion>, String>, String) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let answer = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut part = [0; 1024];
            while !request.ends_with(b"\r\n\r\n") {
                let n = stream.read(&mut part).unwrap();
                request.extend_from_slice(&part[..n]);
            }
            stream.write_all(answer.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        let result = ask(&base, "0.2.0");
        (result, server.join().unwrap())
    }

    #[test]
    fn the_request_says_only_the_apps_name() {
        let body = json!([{"tag_name": "v0.3.0", "body": "Better"}]).to_string();
        let (result, request) = served("200 OK", &body);
        assert_eq!(
            result,
            Ok(Some(NewVersion {
                version: "0.3.0".into(),
                notes: "Better".into()
            }))
        );
        let request = request.to_lowercase();
        assert!(request.starts_with("get /repos/d3nisty/onyxcast/releases?per_page=30 "));
        assert!(request.contains("user-agent: onyxcast\r\n"), "{request}");
        let headers: Vec<&str> = (request.lines().skip(1))
            .filter_map(|line| line.split_once(':'))
            .map(|(name, _)| name)
            .collect();
        for header in headers {
            let plain = [
                "host",
                "user-agent",
                "accept",
                "accept-encoding",
                "connection",
            ];
            assert!(plain.contains(&header), "{header}");
        }
    }

    #[test]
    fn nothing_published_is_no_failure() {
        assert_eq!(served("200 OK", "[]").0, Ok(None));
        assert_eq!(served("404 Not Found", "{}").0, Ok(None));
    }

    #[test]
    fn failures_are_words() {
        let why = |status, body| served(status, body).0.unwrap_err();
        assert!(why("403 Forbidden", "{}").contains("later"));
        assert!(why("500 Oops", "").contains("500"));
        assert!(why("200 OK", "<html>").contains("can't be read"));
        assert!(why("200 OK", r#"{"message": "x"}"#).contains("can't be read"));
    }
}
