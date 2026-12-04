use std::collections::HashMap;
use std::sync::Arc;

use handlebars::Handlebars;
use http::StatusCode;
use http::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use warp::{Filter, Reply};

use crate::config::Config;
use crate::routes::{Request, Response, Route, Router, normalize};
use crate::static_assets;
use crate::templates;

const MAX_BODY_BYTES: usize = 64 * 1024;
const CSP: &str = "default-src 'self'; img-src 'self' data:; style-src 'self'; \
     script-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'self'; \
     form-action 'self'; frame-ancestors 'none'";

pub async fn serve(config: Config, routes: Vec<Route>) {
    // --- Templates ---
    let mut hb = Handlebars::new();
    hb.set_strict_mode(true);
    templates::register_all(&mut hb, &config.templates_dir);
    let hb: Arc<Handlebars<'static>> = Arc::new(hb);

    // --- Static assets: preloaded, pre-compressed, content-hashed ---
    let assets = Arc::new(static_assets::load(&config.static_dir));
    let versions = assets.versions();

    // --- Route table (path + method -> handler) ---
    let router = Arc::new(Router::new(routes, versions));

    // --- One handler for every method and path; the router does the rest ---
    let pages = warp::any()
        .and(warp::method())
        .and(warp::path::tail())
        .and(warp::query::query::<HashMap<String, String>>())
        .and(warp::header::optional::<String>("content-type"))
        .and(warp::header::optional::<String>("accept-encoding"))
        .and(warp::body::bytes())
        .then(
            move |method, tail: warp::path::Tail, query, content_type, accept_encoding, body: bytes::Bytes| {
                let router = Arc::clone(&router);
                let hb = Arc::clone(&hb);
                async move {
                    let req = Request {
                        method,
                        path: normalize(tail.as_str()),
                        query,
                        content_type,
                        body: body.to_vec(),
                    };

                    let response = if req.body.len() > MAX_BODY_BYTES {
                        Response::json(&json!({ "error": "payload too large" }))
                            .with_status(StatusCode::PAYLOAD_TOO_LARGE)
                    } else {
                        router.dispatch(req, &hb).await
                    };
                    into_warp(brotli_if_requested(response, &accept_encoding))
                }
            },
        );

    // --- Static files: served from memory, versioned URLs + immutable cache ---
    let static_files = warp::path("static")
        .and(warp::path::tail())
        .and(warp::method())
        .and(warp::header::optional::<String>("accept-encoding"))
        .and_then(move |tail: warp::path::Tail, method, accept_encoding: Option<String>| {
            let assets = Arc::clone(&assets);
            async move {
                if method != http::Method::GET && method != http::Method::HEAD {
                    return Err(warp::reject::not_found());
                }
                let Some(asset) = assets.get(tail.as_str()) else {
                    return Err(warp::reject::not_found());
                };

                let brotli = accept_encoding.as_deref().is_some_and(|ae| ae.contains("br"));
                let mut response = Response {
                    status: StatusCode::OK,
                    content_type: asset.content_type.clone(),
                    headers: Vec::new(),
                    body: if method == http::Method::HEAD {
                        Vec::new()
                    } else if brotli {
                        asset.br.clone().unwrap_or_else(|| asset.raw.clone()).to_vec()
                    } else {
                        asset.raw.to_vec()
                    },
                };
                if brotli && asset.br.is_some() {
                    response = response
                        .with_header("content-encoding", "br")
                        .with_header("vary", "accept-encoding");
                }
                let response = response.with_header(
                    "cache-control",
                    "public, max-age=31536000, immutable",
                );
                Ok::<_, warp::Rejection>(into_warp(response))
            }
        });

    // --- Combine: static first, then pages (404 fallback baked in) ---
    let routes = static_files.or(pages);

    // --- Bind & graceful shutdown ---
    let listener = TcpListener::bind(config.bind_addr)
        .await
        .unwrap_or_else(|e| panic!("Failed to bind to {}: {}", config.bind_addr, e));

    let mut sigterm = signal(SignalKind::terminate()).expect("SIGTERM register failed");
    let mut sigint = signal(SignalKind::interrupt()).expect("SIGINT register failed");

    println!("Server is up on {}", config.bind_addr);

    warp::serve(routes)
        .incoming(listener)
        .graceful(async move {
            tokio::select! {
                _ = sigterm.recv() => {},
                _ = sigint.recv() => {},
            }
        })
        .run()
        .await;
}

/// Compress page responses only when the client negotiated brotli.
/// (warp's own `compression::brotli()` filters unconditionally, ignoring
/// `Accept-Encoding` and `Vary` — that breaks bare clients and caches.)
fn brotli_if_requested(mut response: Response, accept_encoding: &Option<String>) -> Response {
    if response.body.is_empty()
        || !accept_encoding.as_deref().is_some_and(|ae| ae.contains("br"))
    {
        return response;
    }
    response.body = static_assets::brotli_encode(&response.body, 5);
    response
        .with_header("content-encoding", "br")
        .with_header("vary", "accept-encoding")
}

/// Turn a router [`Response`] into a warp response, adding security headers.
fn into_warp(response: Response) -> warp::reply::Response {
    let mut http_response = http::Response::new(response.body);
    *http_response.status_mut() = response.status;

    if let Ok(value) = HeaderValue::from_str(&response.content_type) {
        http_response.headers_mut().insert(CONTENT_TYPE, value);
    }
    for (name, value) in response.headers {
        let parsed_name = HeaderName::from_bytes(name.as_bytes());
        let parsed_value = HeaderValue::from_str(&value);
        match (parsed_name, parsed_value) {
            (Ok(name), Ok(value)) => {
                http_response.headers_mut().insert(name, value);
            }
            _ => eprintln!("Ignoring invalid header: {name}"),
        }
    }

    let headers = http_response.headers_mut();
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_str(CSP).expect("valid CSP"),
    );

    http_response.into_response()
}
