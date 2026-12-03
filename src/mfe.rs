//! The micro-frontend's files (`mfe/dist`, built by Vite), embedded in the binary and served
//! at `/mfe/delivery/`. `remote.js` is the stable entry and is revalidated on every load; the
//! hashed chunks it imports never change and are cached for a year.

use axum::extract::Path;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "mfe/dist/"]
#[allow_missing = true]
struct Assets;

pub async fn serve(Path(path): Path<String>) -> Response {
    asset(&path)
}

/// The line that switches the micro-frontend's planted defects on, before `remote.js`.
const BUG_MODE_LINE: &str = "globalThis.__DELIVERY_BUG_MODE__ = true;\n";

fn asset(path: &str) -> Response {
    let Some(file) = Assets::get(path) else {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    };
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let mut body = file.data.into_owned();
    // Bug mode B49.
    if path == "remote.js" && crate::bugs::on(crate::bugs::Bug::B49) {
        body.splice(0..0, BUG_MODE_LINE.bytes());
    }
    (
        [
            (header::CONTENT_TYPE, mime.as_ref().to_owned()),
            (header::CACHE_CONTROL, cache.to_owned()),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".to_owned()),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bugs::with_mode;
    use http_body_util::BodyExt;

    fn body(response: Response) -> Vec<u8> {
        let collected = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(response.into_body().collect())
            .unwrap();
        collected.to_bytes().to_vec()
    }

    /// The built `remote.js` and one hashed chunk, or `None` before `npm run build`.
    fn built() -> Option<(Vec<u8>, Option<String>)> {
        let remote = Assets::get("remote.js")?.data.into_owned();
        let chunk = Assets::iter()
            .find(|name| name.starts_with("assets/"))
            .map(std::borrow::Cow::into_owned);
        Some((remote, chunk))
    }

    #[test]
    fn bug_mode_b49_switches_the_micro_frontend_on() {
        let Some((original, chunk)) = built() else {
            assert!(
                std::env::var_os("CI").is_none(),
                "CI builds the micro-frontend before the tests"
            );
            return;
        };
        let on = with_mode(true, || asset("remote.js"));
        assert_eq!(on.headers()[header::CACHE_CONTROL], "no-cache");
        let mut expected = BUG_MODE_LINE.as_bytes().to_vec();
        expected.extend_from_slice(&original);
        assert_eq!(body(on), expected);

        assert_eq!(body(with_mode(false, || asset("remote.js"))), original);
        assert_eq!(body(asset("remote.js")), original);

        if let Some(chunk) = chunk {
            let untouched = Assets::get(&chunk).unwrap().data.into_owned();
            assert_eq!(body(with_mode(true, || asset(&chunk))), untouched);
        }
        assert_eq!(
            with_mode(true, || asset("nope.js")).status(),
            StatusCode::NOT_FOUND
        );
    }
}
