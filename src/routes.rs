use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use handlebars::Handlebars;
use http::{Method, StatusCode};
use serde_json::{Value, json};

/// Normalize a path for route matching: "" is the site root,
/// "about" matches "/about" and "/about/".
pub fn normalize(path: &str) -> String {
    path.trim_matches('/').to_owned()
}

/// The request exactly as a handler sees it.
/// Fields/methods are kept as the handler API even while unused.
#[allow(dead_code)]
pub struct Request {
    pub method: Method,
    /// Normalized request path (see [`normalize`]).
    pub path: String,
    pub query: HashMap<String, String>,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

#[allow(dead_code)]
impl Request {
    pub fn query_param(&self, key: &str) -> Option<&str> {
        self.query.get(key).map(String::as_str)
    }

    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn body_json(&self) -> Result<Value, serde_json::Error> {
        serde_json::from_slice(&self.body)
    }
}

/// What a handler decided to send back: status, content type,
/// extra headers, and body.
pub struct Response {
    pub status: StatusCode,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[allow(dead_code)]
impl Response {
    fn new(status: StatusCode, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type: content_type.to_owned(),
            headers: Vec::new(),
            body,
        }
    }

    pub fn html(body: impl Into<String>) -> Self {
        Self::new(
            StatusCode::OK,
            "text/html; charset=utf-8",
            body.into().into_bytes(),
        )
    }

    pub fn json(value: &Value) -> Self {
        Self::new(
            StatusCode::OK,
            "application/json",
            serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec()),
        )
    }

    pub fn text(body: impl Into<String>) -> Self {
        Self::new(
            StatusCode::OK,
            "text/plain; charset=utf-8",
            body.into().into_bytes(),
        )
    }

    pub fn empty(status: StatusCode) -> Self {
        Self::new(status, "text/plain; charset=utf-8", Vec::new())
    }

    pub fn redirect(location: impl Into<String>) -> Self {
        Self::empty(StatusCode::SEE_OTHER).with_header("location", location)
    }

    pub fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// Everything a handler owns: the request plus the shared template engine.
#[allow(dead_code)]
pub struct Ctx {
    pub req: Request,
    pub hb: Arc<Handlebars<'static>>,
    /// Content hashes for cache-busting static asset URLs (`{{v.style}}`, ...).
    pub v: Arc<Value>,
}

impl Ctx {
    /// Render a registered template into an HTML response.
    /// Template errors become a 500.
    pub fn render(&self, template: &str, data: &Value) -> Response {
        let mut data = data.clone();
        if let Some(obj) = data.as_object_mut() {
            obj.insert("v".to_string(), (*self.v).clone());
        }
        match self.hb.render(template, &data) {
            Ok(html) => Response::html(html),
            Err(e) => {
                eprintln!("Template error for {template}: {e}");
                Response::html("<h1>500 — Internal Server Error</h1>")
                    .with_status(StatusCode::INTERNAL_SERVER_ERROR)
            }
        }
    }

    /// Render a template with an empty data object.
    pub fn page(&self, template: &str) -> Response {
        self.render(template, &json!({}))
    }
}

/// The boxed future every handler is stored as. The boxing is unavoidable:
/// each `async` block has its own anonymous type, so they can only share one
/// `Vec` after erasure. It happens here, in `Route::new`, never in user code.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

type ErasedHandler = Arc<dyn Fn(Ctx) -> BoxFuture<'static, Response> + Send + Sync>;

pub struct Route {
    pub method: Method,
    /// Normalized path to match (see [`normalize`]).
    pub path: String,
    handler: ErasedHandler,
}

#[allow(dead_code)]
impl Route {
    /// Wrap any async function or `|ctx| async move { ... }` closure.
    /// Slow work (databases, outbound HTTP) can be awaited without
    /// blocking a runtime thread.
    pub fn new<F, Fut>(method: Method, path: &str, handler: F) -> Self
    where
        F: Fn(Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        Self {
            method,
            path: normalize(path),
            handler: Arc::new(move |ctx| Box::pin(handler(ctx))),
        }
    }

    pub fn get<F, Fut>(path: &str, handler: F) -> Self
    where
        F: Fn(Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        Self::new(Method::GET, path, handler)
    }

    pub fn post<F, Fut>(path: &str, handler: F) -> Self
    where
        F: Fn(Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        Self::new(Method::POST, path, handler)
    }

    pub fn put<F, Fut>(path: &str, handler: F) -> Self
    where
        F: Fn(Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        Self::new(Method::PUT, path, handler)
    }

    pub fn patch<F, Fut>(path: &str, handler: F) -> Self
    where
        F: Fn(Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        Self::new(Method::PATCH, path, handler)
    }

    pub fn delete<F, Fut>(path: &str, handler: F) -> Self
    where
        F: Fn(Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        Self::new(Method::DELETE, path, handler)
    }
}

/// Matches a normalized path + method to a handler.
pub struct Router {
    by_path: HashMap<String, Vec<(Method, ErasedHandler)>>,
    versions: Arc<Value>,
}

impl Router {
    pub fn new(routes: Vec<Route>, versions: Value) -> Self {
        let mut by_path: HashMap<String, Vec<(Method, ErasedHandler)>> = HashMap::new();
        for route in routes {
            by_path
                .entry(route.path)
                .or_default()
                .push((route.method, route.handler));
        }
        Self {
            by_path,
            versions: Arc::new(versions),
        }
    }

    pub async fn dispatch(&self, req: Request, hb: &Arc<Handlebars<'static>>) -> Response {
        let Some(handlers) = self.by_path.get(&req.path) else {
            return self.not_found(hb);
        };

        // HEAD reuses the GET handler; the body gets stripped afterwards.
        let is_head = req.method == Method::HEAD;
        let wanted = if is_head {
            &Method::GET
        } else {
            &req.method
        };

        let response = match handlers.iter().find(|(method, _)| method == wanted) {
            Some((_, handler)) => handler(Ctx {
                req,
                hb: Arc::clone(hb),
                v: Arc::clone(&self.versions),
            })
            .await,
            None => {
                let allow = handlers
                    .iter()
                    .map(|(method, _)| method.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Response::text("405 — Method Not Allowed")
                    .with_status(StatusCode::METHOD_NOT_ALLOWED)
                    .with_header("allow", allow)
            }
        };

        if is_head {
            return Response {
                body: Vec::new(),
                ..response
            };
        }
        response
    }

    fn not_found(&self, hb: &Arc<Handlebars<'static>>) -> Response {
        let data = json!({ "v": &*self.versions });
        let response = match hb.render("404.html", &data) {
            Ok(html) => Response::html(html),
            Err(_) => Response::html("<h1>404 — Not Found</h1>"),
        };
        response.with_status(StatusCode::NOT_FOUND)
    }
}
