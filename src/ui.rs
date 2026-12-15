pub const UI_CSP: &str = "default-src 'self'; img-src 'self'; script-src 'self'; style-src 'self'";
pub const UI_INDEX_CONTENT_TYPE: &str = "text/html; charset=utf-8";
pub const UI_JS_CONTENT_TYPE: &str = "text/javascript; charset=utf-8";
pub const UI_CSS_CONTENT_TYPE: &str = "text/css; charset=utf-8";
pub const UI_SVG_CONTENT_TYPE: &str = "image/svg+xml";

pub struct EmbeddedAsset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub body: &'static [u8],
}

const INDEX_HTML: &[u8] = include_bytes!("../web/dist/index.html");
const APP_JS: &[u8] = include_bytes!("../web/dist/assets/app.js");
const APP_CSS: &[u8] = include_bytes!("../web/dist/assets/app.css");
const FAVICON_SVG: &[u8] = include_bytes!("../web/dist/favicon.svg");

pub const EMBEDDED_ASSETS: &[EmbeddedAsset] = &[
    EmbeddedAsset {
        path: "/ui",
        content_type: UI_INDEX_CONTENT_TYPE,
        body: INDEX_HTML,
    },
    EmbeddedAsset {
        path: "/ui/",
        content_type: UI_INDEX_CONTENT_TYPE,
        body: INDEX_HTML,
    },
    EmbeddedAsset {
        path: "/ui/index.html",
        content_type: UI_INDEX_CONTENT_TYPE,
        body: INDEX_HTML,
    },
    EmbeddedAsset {
        path: "/ui/assets/app.js",
        content_type: UI_JS_CONTENT_TYPE,
        body: APP_JS,
    },
    EmbeddedAsset {
        path: "/ui/assets/app.css",
        content_type: UI_CSS_CONTENT_TYPE,
        body: APP_CSS,
    },
    EmbeddedAsset {
        path: "/ui/favicon.svg",
        content_type: UI_SVG_CONTENT_TYPE,
        body: FAVICON_SVG,
    },
];

pub fn is_ui_path(path: &str) -> bool {
    path == "/ui" || path.starts_with("/ui/")
}

pub fn find_embedded_asset(path: &str) -> Option<&'static EmbeddedAsset> {
    EMBEDDED_ASSETS.iter().find(|asset| asset.path == path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_asset_allowlist_is_explicit_and_serves_the_built_bundle() {
        assert_eq!(EMBEDDED_ASSETS.len(), 6);
        for asset in EMBEDDED_ASSETS {
            assert!(!asset.body.is_empty(), "{} is empty", asset.path);
            assert_eq!(
                find_embedded_asset(asset.path).map(|a| a.path),
                Some(asset.path)
            );
        }
        let index = std::str::from_utf8(INDEX_HTML).unwrap();
        assert!(index.contains("/ui/assets/app.js"));
        assert!(index.contains("/ui/assets/app.css"));
        assert!(!index.contains("http://"));
        assert!(!index.contains("https://"));
        assert!(std::str::from_utf8(APP_JS).unwrap().contains("Pharus"));
        assert!(std::str::from_utf8(APP_CSS).unwrap().contains("--accent"));
        assert!(std::str::from_utf8(FAVICON_SVG)
            .unwrap()
            .starts_with("<svg"));
    }

    #[test]
    fn ui_paths_and_unknown_or_traversal_assets_are_rejected() {
        assert!(is_ui_path("/ui"));
        assert!(is_ui_path("/ui/"));
        assert!(is_ui_path("/ui/assets/app.js"));
        assert!(!is_ui_path("/uix"));
        assert!(!is_ui_path("/ui-does-not-exist"));
        for path in [
            "/ui/unknown",
            "/ui/assets/../index.html",
            "/ui/assets/%2e%2e/index.html",
            "/ui/../../Cargo.toml",
            "/ui/assets/app.js/",
            "/ui//assets/app.js",
        ] {
            assert!(
                find_embedded_asset(path).is_none(),
                "unexpected asset {path}"
            );
        }
    }
}
