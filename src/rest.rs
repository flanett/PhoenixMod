use crate::plugins::PluginState;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use bytes::Bytes;
use serde_json::Value;
use std::sync::Arc;
use tracing::{debug, error, info};

fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
            | "accept-encoding"
    )
}

pub async fn handle_rest(req: Request<Body>, state: Arc<PluginState>) -> Response<Body> {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let raw_path = uri.path().to_string();
    let query = uri.query().map(|q| format!("?{}", q)).unwrap_or_default();

    // MessageLogger local cached media (served over local HTTPS discord.com so deleted photos render inline!)
    if method == Method::GET && raw_path.starts_with("/__pm_media/") {
        let name = raw_path.trim_start_matches("/__pm_media/");
        if let Some((bytes, ct)) = crate::plugins::read_cached_media(name) {
            return Response::builder()
                .status(StatusCode::OK)
                .header("content-type", ct)
                .header("cache-control", "public, max-age=31536000")
                .body(Body::from(bytes))
                .unwrap();
        }
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .unwrap();
    }

    // NoTrack + SilentTyping check
    if state.is_tracking_path(&raw_path)
        || (method == Method::POST && state.is_typing_blocked(&raw_path))
    {
        debug!("Blocked locally: {} {}", method, raw_path);
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty())
            .unwrap();
    }

    // Normalize path: if LIBDISCORD_API_BASE was set to http://127.0.0.1:8899/api/v9, path already starts with /api/
    let upstream_path = if raw_path.starts_with("/api/") {
        raw_path.clone()
    } else {
        format!("/api/v9{}", raw_path)
    };
    let cfg = state.cfg();
    let upstream_url = format!(
        "{}{}{}",
        cfg.upstream_api.trim_end_matches('/'),
        upstream_path,
        query
    );

    let req_headers = req.headers().clone();
    let body_bytes = match axum::body::to_bytes(req.into_body(), 32 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            error!("Failed reading request body: {}", e);
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(Body::empty())
                .unwrap();
        }
    };

    // ShowHiddenChannels: intercept GET /channels/{hidden_id}/messages with local "No Access" card (no 403)
    if method == Method::GET {
        if let Some(lock_json) = state.try_hidden_channel_lock_screen(&upstream_path).await {
            return Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .body(Body::from(lock_json))
                .unwrap();
        }
    }

    // MessageLogger: if user clicks Delete on an already-deleted logged message, dismiss it locally (204)
    if method == Method::DELETE && state.try_dismiss_deleted_message(&upstream_path).await {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty())
            .unwrap();
    }

    // Outgoing plugin hooks: !clearlog + FakeNitro + NoReplyMention + ClearURLs + FixEmbeds + AnonymiseFileNames
    let is_msg_req = (method == Method::POST || method == Method::PATCH)
        && upstream_path.contains("/channels/")
        && (upstream_path.ends_with("/messages") || upstream_path.contains("/messages/"));
    let is_attach_req = method == Method::POST
        && upstream_path.contains("/channels/")
        && upstream_path.ends_with("/attachments");

    let final_body = if (is_msg_req || is_attach_req) && !body_bytes.is_empty() {
        if let Ok(mut json) = serde_json::from_slice::<Value>(&body_bytes) {
            if is_msg_req {
                if method == Method::POST
                    && state
                        .try_handle_clearlog_command(&upstream_path, &json)
                        .await
                {
                    return Response::builder()
                        .status(StatusCode::NO_CONTENT)
                        .body(Body::empty())
                        .unwrap();
                }
                state
                    .apply_outgoing_message_plugins(&upstream_path, method == Method::POST, &mut json)
                    .await;
            }
            if is_attach_req || is_msg_req {
                state.apply_anonymise_filenames(&mut json);
            }
            Bytes::from(json.to_string())
        } else {
            body_bytes
        }
    } else {
        body_bytes
    };

    let build_req = |client: &reqwest::Client| {
        let mut r = client.request(method.clone(), &upstream_url);
        for (k, v) in req_headers.iter() {
            let name = k.as_str().to_ascii_lowercase();
            if !is_hop_by_hop(&name) {
                r = r.header(k.as_str(), v.as_bytes());
            }
        }
        if !final_body.is_empty() {
            r = r.body(final_body.clone());
        }
        r
    };

    let used_proxy = state.use_upstream_proxy();
    let send_res = match build_req(state.http_client()).send().await {
        Ok(r) => Ok(r),
        Err(_) if used_proxy => {
            state.mark_proxy_down();
            build_req(&state.http_direct).send().await
        }
        Err(e) => Err(e),
    };

    let upstream_resp = match send_res {
        Ok(r) => r,
        Err(e) => {
            error!("Upstream REST error for {}: {}", upstream_url, e);
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .body(Body::from(format!("upstream error: {}", e)))
                .unwrap();
        }
    };

    let status = upstream_resp.status();
    let resp_headers = upstream_resp.headers().clone();
    let is_json = resp_headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|ct| ct.contains("application/json"))
        .unwrap_or(false);

    let mut resp_bytes = match upstream_resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            error!("Failed reading upstream body: {}", e);
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .body(Body::empty())
                .unwrap();
        }
    };

    // Incoming REST JSON plugins (fast-path skip for untouched endpoints and unmodified JSON)
    if is_json
        && status.is_success()
        && !resp_bytes.is_empty()
        && PluginState::needs_rest_response_processing(&upstream_path)
    {
        if let Ok(mut json) = serde_json::from_slice::<Value>(&resp_bytes) {
            if state.process_rest_response(&upstream_path, &mut json).await {
                resp_bytes = Bytes::from(json.to_string());
            }
        }
    }

    let mut builder = Response::builder().status(status);
    if let Some(headers_mut) = builder.headers_mut() {
        copy_response_headers(&resp_headers, headers_mut);
    }
    info!("REST {} {} -> {}", method, upstream_path, status.as_u16());
    builder.body(Body::from(resp_bytes)).unwrap()
}

fn copy_response_headers(src: &HeaderMap, dst: &mut HeaderMap) {
    for (k, v) in src.iter() {
        let lower = k.as_str().to_ascii_lowercase();
        if is_hop_by_hop(&lower) || lower == "content-encoding" {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            dst.append(name, val);
        }
    }
}
