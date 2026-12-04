mod config;
mod routes;
mod server;
mod static_assets;
mod templates;

use jiff::Timestamp;
use serde_json::json;

use routes::{Response, Route};

#[tokio::main]
async fn main() {
    // The route table. Each entry is a path, a method, and an inline async
    // handler that decides what to return and how.
    let routes = vec![
        Route::get("", |ctx| async move {
            ctx.render("index.html", &json!({ "exactage": (Timestamp::now().duration_since(Timestamp::from_second(1150215360).expect("Invalid timestamp")).as_hours() as f64 / (365.2425 * 24.0)).floor().to_string() }))
        }),
        Route::get("404", |ctx| async move { ctx.page("404.html") }),
        // Kubernetes liveness/readiness probe.
        Route::get("health", |_| async {
            Response::json(&json!({ "status": "ok" }))
        }),
        // Add new routes here:
        //
        // Route::get("about", |ctx| async move { ctx.page("about.html") }),
        //
        // Route::post("echo", |ctx| async move {
        //     let payload = slow_database_lookup(ctx.req.query_param("id")).await;
        //     match ctx.req.body_json() {
        //         Ok(body) => Response::json(&json!({ "ok": true, "received": body, "payload": payload })),
        //         Err(_) => Response::json(&json!({ "error": "invalid JSON body" }))
        //             .with_status(StatusCode::BAD_REQUEST),
        //     }
        // }),
        //
        // Named async fns work too:
        //
        // async fn status(_ctx: Ctx) -> Response {
        //     Response::json(&json!({ "ok": true }))
        // }
        // Route::get("status", status),
    ];

    server::serve(config::Config::default(), routes).await;
}
