//! Local HTTP API so other apps (OpenWhisper, editors, the review window)
//! share one engine and one loaded model.
//!
//! POST /v1/check    CheckRequest  -> CheckResult
//! POST /v1/rewrite  CheckRequest  -> RewriteResult
//! POST /v1/proofread  CheckRequest + {"instruction": ".."} -> ProofreadResult
//! POST /v1/notes    {"note": ".."}  remembers a style note; GET lists them
//! POST /v1/reject   {"original": "..", "replacement": ".."}  never suggests it again
//! POST /v1/words    {"word": ".."}  adds to the dictionary
//! POST /v1/ignore   {"id": ".."}    hides a suggestion
//! GET  /v1/status   what the desktop app last checked
//! GET  /v1/underlines  the underlines on screen
//! GET  /health

use std::io::Read;
use std::sync::{Arc, Mutex};

use openproof_core::{CheckRequest, Engine};
use serde_json::{Value, json};
use tiny_http::{Header, Method, Request, Response, Server};

pub const DEFAULT_PORT: u16 = 38111;

/// What the desktop app last did (badge state, app, counts), for
/// `GET /v1/status`, diagnostics and tests.
static STATUS: Mutex<Option<Value>> = Mutex::new(None);

pub fn set_status(v: Value) {
    *STATUS.lock().unwrap() = Some(v);
}

/// The underlines on screen, for `GET /v1/underlines` (tests).
static UNDERLINES: Mutex<Option<Value>> = Mutex::new(None);

pub fn set_underlines(v: Value) {
    *UNDERLINES.lock().unwrap() = Some(v);
}

/// Binds the preferred port, or the next free one, and records the port in
/// `api-port.txt` so other apps can find it.
pub fn bind(engine: &Engine, preferred: u16) -> Result<(Server, u16), String> {
    let mut last_err = String::new();
    for port in (preferred..preferred.saturating_add(20)).chain([0]) {
        match Server::http(("127.0.0.1", port)) {
            Ok(server) => {
                let port = server.server_addr().to_ip().map_or(port, |a| a.port());
                let file = engine.paths().root.join("api-port.txt");
                let _ = std::fs::create_dir_all(&engine.paths().root);
                let _ = std::fs::write(file, port.to_string());
                return Ok((server, port));
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("cannot open a local port: {last_err}"))
}

pub fn serve(engine: Arc<Engine>, server: Server) -> Result<(), String> {
    for request in server.incoming_requests() {
        let engine = engine.clone();
        // Model calls take ~1 s; don't block quick rule checks behind them.
        std::thread::spawn(move || handle(&engine, request));
    }
    Ok(())
}

fn handle(engine: &Engine, mut request: Request) {
    // Browsers send Origin on cross-site requests; only local apps may call us.
    if request.headers().iter().any(|h| h.field.equiv("Origin")) {
        let _ = request.respond(Response::from_string("forbidden").with_status_code(403));
        return;
    }
    let mut body = String::new();
    let _ = request.as_reader().take(1 << 20).read_to_string(&mut body);
    let (status, value) = route(engine, request.method(), request.url(), &body);
    let header = Header::from_bytes("Content-Type", "application/json").unwrap();
    let _ = request.respond(Response::from_string(value.to_string()).with_status_code(status).with_header(header));
}

fn route(engine: &Engine, method: &Method, url: &str, body: &str) -> (u16, Value) {
    let parse = |b: &str| serde_json::from_str::<Value>(b).map_err(|e| e.to_string());
    match (method, url) {
        (Method::Get, "/v1/status") => (200, STATUS.lock().unwrap().clone().unwrap_or(json!({}))),
        (Method::Get, "/v1/underlines") => (200, UNDERLINES.lock().unwrap().clone().unwrap_or(json!([]))),
        (Method::Get, "/health") => (200, json!({"ok": true, "model": engine.llm().map(|l| l.describe()), "loaded": engine.llm().map(|l| l.is_loaded())})),
        (Method::Post, "/v1/check") => match serde_json::from_str::<CheckRequest>(body) {
            Ok(req) => (200, serde_json::to_value(engine.check(&req)).unwrap()),
            Err(e) => (400, json!({"error": e.to_string()})),
        },
        (Method::Post, "/v1/rewrite") => match serde_json::from_str::<CheckRequest>(body) {
            Ok(req) => match engine.rewrite(&req) {
                Ok(r) => (200, serde_json::to_value(r).unwrap()),
                Err(e) => (503, json!({"error": e})),
            },
            Err(e) => (400, json!({"error": e.to_string()})),
        },
        (Method::Post, "/v1/proofread") => match serde_json::from_str::<CheckRequest>(body) {
            Ok(req) => {
                let instruction = parse(body).ok().and_then(|v| v["instruction"].as_str().map(str::to_string)).unwrap_or_default();
                (200, serde_json::to_value(engine.proofread(&req, &instruction)).unwrap())
            }
            Err(e) => (400, json!({"error": e.to_string()})),
        },
        (Method::Get, "/v1/notes") => (200, json!({"notes": engine.notes()})),
        (Method::Post, "/v1/notes") => match parse(body).and_then(|v| engine.add_note(v["note"].as_str().unwrap_or(""))) {
            Ok(()) => (200, json!({"ok": true})),
            Err(e) => (400, json!({"error": e})),
        },
        (Method::Post, "/v1/reject") => match parse(body).and_then(|v| engine.reject(v["original"].as_str().unwrap_or(""), v["replacement"].as_str().unwrap_or(""))) {
            Ok(()) => (200, json!({"ok": true})),
            Err(e) => (400, json!({"error": e})),
        },
        (Method::Post, "/v1/words") => match parse(body).and_then(|v| engine.add_word(v["word"].as_str().unwrap_or(""))) {
            Ok(()) => (200, json!({"ok": true})),
            Err(e) => (400, json!({"error": e})),
        },
        (Method::Post, "/v1/ignore") => match parse(body).and_then(|v| engine.ignore(v["id"].as_str().unwrap_or(""))) {
            Ok(()) => (200, json!({"ok": true})),
            Err(e) => (400, json!({"error": e})),
        },
        _ => (404, json!({"error": "not found"})),
    }
}

/// Client used by the review window to reach the running app.
pub fn post(port: u16, path: &str, body: &Value) -> Result<Value, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut resp = agent
        .post(&format!("http://127.0.0.1:{port}{path}"))
        .send_json(body)
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let v: Value = resp.body_mut().read_json().map_err(|e| e.to_string())?;
    if status.is_success() { Ok(v) } else { Err(v["error"].as_str().unwrap_or("request failed").to_string()) }
}
