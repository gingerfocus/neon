//! Parses `neon://` deep links sent by Kamio or other apps.
//!
//! Supported routes:
//! - `neon://auth/callback?code=<one_time>&state=<opaque>` (or `?error=cancelled&state=<opaque>`)
//! - `neon://links` or `neon://links?table=<id>`
//! - `neon://publications`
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
        _ => None,
    }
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
        assert_eq!(parse("https://kamio.ink/links"), None);
        assert_eq!(parse("neon://auth/callback?code=only"), None);
        assert_eq!(parse("neon://open?url=javascript:alert(1)"), None);
    }
}
