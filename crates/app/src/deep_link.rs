//! Parses `neon://` deep links sent by Kamio or other apps.
//!
//! Supported routes:
//! - `neon://auth/callback?code=<one_time>&state=<opaque>` (or `?error=cancelled&state=<opaque>`)
//! - `neon://links` or `neon://links?table=<id>`
//! - `neon://publications`
//! - `neon://factory` (the board) or `neon://factory/cards/<id>`
//! - `neon://factory/graph` or `neon://factory/graph?note=<id>&rev=<n>`
//! - `neon://open?path=<vault-rel-path>` or `neon://open?url=<kamio-blob-url>`
//! - `neon://settings`

use percent_encoding::percent_decode_str;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLink {
    AuthCallback {
        state: String,
        code: Option<String>,
        error: Option<String>,
    },
    Links {
        table: Option<String>,
    },
    Publications,
    Factory {
        card: Option<String>,
    },
    FactoryGraph {
        /// A file or synthesis, and the revision to read.
        note: Option<(String, Option<i64>)>,
    },
    OpenPath(String),
    OpenUrl(String),
    Settings,
}

pub fn parse(raw: &str) -> Option<DeepLink> {
    let rest = raw.trim().strip_prefix("neon://")?;
    let (route, query) = rest.split_once('?').unwrap_or((rest, ""));
    let params: Vec<(String, String)> = query
        .split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k.is_empty() {
                return None;
            }
            let decoded = percent_decode_str(&v.replace('+', "%20"))
                .decode_utf8()
                .ok()?
                .into_owned();
            Some((k.to_ascii_lowercase(), decoded))
        })
        .collect();
    let param = |name: &str| {
        params
            .iter()
            .find_map(|(k, v)| (k == name && !v.is_empty()).then(|| v.clone()))
    };

    match route.trim_matches('/') {
        "auth/callback" => {
            let state = param("state")?;
            let (code, error) = (param("code"), param("error"));
            (code.is_some() || error.is_some()).then_some(DeepLink::AuthCallback {
                state,
                code,
                error,
            })
        }
        "links" => Some(DeepLink::Links {
            table: param("table"),
        }),
        "publications" => Some(DeepLink::Publications),
        "open" => param("path").map(DeepLink::OpenPath).or_else(|| {
            param("url")
                .filter(|u| {
                    u.starts_with("https://")
                        || u.starts_with("http://127.0.0.1:")
                        || u.starts_with("http://localhost:")
                })
                .map(DeepLink::OpenUrl)
        }),
        "settings" => Some(DeepLink::Settings),
        "factory" => Some(DeepLink::Factory { card: None }),
        "factory/graph" => {
            let note = match param("note") {
                Some(id) if node_id(&id) => {
                    let rev = param("rev").and_then(|r| r.parse().ok()).filter(|r| *r > 0);
                    Some((id, rev))
                }
                Some(_) => return None,
                None => None,
            };
            Some(DeepLink::FactoryGraph { note })
        }
        route if route.starts_with("factory/cards/") => {
            let id = &route["factory/cards/".len()..];
            card_id(id).then(|| DeepLink::Factory {
                card: Some(id.to_owned()),
            })
        }
        _ => None,
    }
}

/// Whether this can be a Factory card's id, which goes into a request path.
fn card_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether this can be the id of something in the graph: a file, or `study:` and a study.
fn node_id(id: &str) -> bool {
    card_id(id.strip_prefix("study:").unwrap_or(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_supported_deep_links() {
        assert_eq!(
            parse("neon://auth/callback?code=abc123&state=xyz789"),
            Some(DeepLink::AuthCallback {
                state: "xyz789".into(),
                code: Some("abc123".into()),
                error: None,
            })
        );
        assert_eq!(
            parse("neon://auth/callback?error=cancelled&state=xyz789"),
            Some(DeepLink::AuthCallback {
                state: "xyz789".into(),
                code: None,
                error: Some("cancelled".into()),
            })
        );
        assert_eq!(
            parse("neon://links?table=tbl_1"),
            Some(DeepLink::Links {
                table: Some("tbl_1".into()),
            })
        );
        assert_eq!(parse("neon://links"), Some(DeepLink::Links { table: None }));
        assert_eq!(parse("neon://publications"), Some(DeepLink::Publications));
        assert_eq!(
            parse("neon://open?path=Work%2FNote%20One.md"),
            Some(DeepLink::OpenPath("Work/Note One.md".into()))
        );
        assert_eq!(
            parse("neon://open?url=https%3A%2F%2Fkamio.ink%2Fblob%2Fabc.html"),
            Some(DeepLink::OpenUrl("https://kamio.ink/blob/abc.html".into()))
        );
        assert_eq!(
            parse("neon://settings?section=kamio"),
            Some(DeepLink::Settings)
        );
        assert_eq!(
            parse("neon://factory"),
            Some(DeepLink::Factory { card: None })
        );
        assert_eq!(
            parse("neon://factory/cards/0b9c-2f"),
            Some(DeepLink::Factory {
                card: Some("0b9c-2f".into())
            })
        );
        assert_eq!(parse("neon://factory/cards/..%2Fx"), None);
        assert_eq!(parse("neon://factory/cards/a/b"), None);
        let graph = |note: Option<(&str, _)>| {
            let note = note.map(|(id, rev)| (id.to_owned(), rev));
            Some(DeepLink::FactoryGraph { note })
        };
        assert_eq!(parse("neon://factory/graph"), graph(None));
        assert_eq!(
            parse("neon://factory/graph?note=0b9c-2f&rev=3"),
            graph(Some(("0b9c-2f", Some(3))))
        );
        assert_eq!(
            parse("neon://factory/graph?note=study:s1&rev=-1"),
            graph(Some(("study:s1", None)))
        );
        assert_eq!(parse("neon://factory/graph?note=..%2Fx"), None);
        assert_eq!(parse("https://kamio.ink/links"), None);
        assert_eq!(parse("neon://auth/callback?code=only"), None);
        assert_eq!(parse("neon://open?url=javascript:alert(1)"), None);
    }
}
