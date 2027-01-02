//! Compile the workbench into the executable so launching from any working
//! directory serves the same scripts, styles, translations and icons.

use super::DesktopState;
use axum::{http::header, response::IntoResponse, routing::get, Router};

const INDEX_HTML: &str = include_str!("../../web/index.html");
// These are classic scripts sharing one scope. Bootstrap runs last so
// event handlers and sidebar icons are ready before the first render.
const APP_JS: &str = concat!(
    "'use strict';\nconst zhCN=",
    include_str!("../../web/locales/zh-CN.json"),
    ";\n",
    include_str!("../../web/threads.js"),
    "\n",
    include_str!("../../web/checks.js"),
    "\n",
    include_str!("../../web/pilot.js"),
    "\n",
    include_str!("../../web/team.js"),
    "\n",
    include_str!("../../web/parallel-team.js"),
    "\n",
    include_str!("../../web/draft-store.js"),
    "\n",
    include_str!("../../web/draft-ui.js"),
    "\n",
    include_str!("../../web/verification.js"),
    "\n",
    include_str!("../../web/plan-review.js"),
    "\n",
    include_str!("../../web/app.js"),
    "\n",
    include_str!("../../web/chat.js"),
    "\n",
    include_str!("../../web/files.js"),
    "\n",
    include_str!("../../web/artwork.js"),
    "\n",
    include_str!("../../web/kitten-eyes.js"),
    "\n",
    include_str!("../../web/kitten-portrait.js"),
    "\n",
    include_str!("../../web/task-gaze.js"),
    "\n",
    include_str!("../../web/mascot.js"),
    "\n",
    include_str!("../../web/connections.js"),
    "\n",
    include_str!("../../web/api.js"),
    "\n",
    include_str!("../../web/model-picker.js"),
    "\n",
    include_str!("../../web/connection-ui.js"),
    "\n",
    include_str!("../../web/api-files.js"),
    "\n",
    include_str!("../../web/api-agent.js"),
    "\n",
    include_str!("../../web/trace-data.js"),
    "\n",
    include_str!("../../web/trace-chain.js"),
    "\n",
    include_str!("../../web/trace-projection.js"),
    "\n",
    include_str!("../../web/trace-loader.js"),
    "\n",
    include_str!("../../web/trace-view.js"),
    "\n",
    include_str!("../../web/trace-chart.js"),
    "\n",
    include_str!("../../web/trace-inspector.js"),
    "\n",
    include_str!("../../web/chat-trace.js"),
    "\n",
    include_str!("../../web/agent-metrics.js"),
    "\n",
    include_str!("../../web/parallel-trace.js"),
    "\n",
    include_str!("../../web/manager.js"),
    "\n",
    include_str!("../../web/welcome.js"),
    "\n",
    include_str!("../../web/regression-demo.js"),
    "\n",
    include_str!("../../web/editor.js"),
    "\n",
    include_str!("../../web/review.js"),
    "\n",
    include_str!("../../web/delivery.js"),
    "\n",
    include_str!("../../web/local-checks-model.js"),
    "\n",
    include_str!("../../web/local-checks-scope.js"),
    "\n",
    include_str!("../../web/local-checks-repair.js"),
    "\n",
    include_str!("../../web/local-checks.js"),
    "\n",
    include_str!("../../web/originals.js"),
    "\n",
    include_str!("../../web/projects.js"),
    "\n",
    include_str!("../../web/memory.js"),
    "\n",
    include_str!("../../web/policy.js"),
    "\n",
    include_str!("../../web/preflight.js"),
    "\n",
    include_str!("../../web/handoff.js"),
    "\n",
    include_str!("../../web/usage.js"),
    "\n",
    include_str!("../../web/changes.js"),
    "\ntranslate(); sync(); artwork();\n"
);
const STYLE_CSS: &str = concat!(
    include_str!("../../web/style.css"),
    "\n",
    include_str!("../../web/manager.css"),
    "\n",
    include_str!("../../web/welcome.css"),
    "\n",
    include_str!("../../web/regression-demo.css"),
    "\n",
    include_str!("../../web/pilot.css"),
    "\n",
    include_str!("../../web/projects.css"),
    "\n",
    include_str!("../../web/memory.css"),
    "\n",
    include_str!("../../web/changes.css"),
    "\n",
    include_str!("../../web/handoff.css"),
    "\n",
    include_str!("../../web/connections.css"),
    "\n",
    include_str!("../../web/trace.css"),
    "\n",
    include_str!("../../web/team.css"),
    "\n",
    include_str!("../../web/chat-trace.css"),
    "\n",
    include_str!("../../web/agent-metrics.css"),
    "\n",
    include_str!("../../web/parallel-team.css"),
    "\n",
    include_str!("../../web/parallel-trace.css"),
    "\n",
    include_str!("../../web/composer.css"),
    "\n",
    include_str!("../../web/drafts.css"),
    "\n",
    include_str!("../../web/plan-review.css"),
    "\n",
    include_str!("../../web/verification.css"),
    "\n",
    include_str!("../../web/local-checks.css")
);

fn asset(content_type: &'static str, bytes: &'static [u8]) -> impl IntoResponse {
    // The executable may be rebuilt at the same URL between app launches.
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
}

pub(super) fn routes() -> Router<DesktopState> {
    let icon = || async { asset("image/x-icon", include_bytes!("../../web/navo.ico")) };
    Router::new()
        .route(
            "/",
            get(|| async { asset("text/html; charset=utf-8", INDEX_HTML.as_bytes()) }),
        )
        .route(
            "/assets/app.js",
            get(|| async { asset("application/javascript; charset=utf-8", APP_JS.as_bytes()) }),
        )
        .route(
            "/assets/style.css",
            get(|| async { asset("text/css; charset=utf-8", STYLE_CSS.as_bytes()) }),
        )
        .route("/favicon.ico", get(icon))
        .route("/assets/navo.ico", get(icon))
        .route(
            "/assets/navo.svg",
            get(|| async { asset("image/svg+xml", include_bytes!("../../web/navo.svg")) }),
        )
        .route(
            "/assets/navo.png",
            get(|| async { asset("image/png", include_bytes!("../../web/navo.png")) }),
        )
        .route(
            "/assets/kitten.png",
            get(|| async { asset("image/png", include_bytes!("../../web/kitten.png")) }),
        )
        .route(
            "/manifest.webmanifest",
            get(|| async {
                asset(
                    "application/manifest+json",
                    include_bytes!("../../web/manifest.webmanifest"),
                )
            }),
        )
}
