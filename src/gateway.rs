use crate::dns;
use crate::mitm::connect_via_http_proxy;
use crate::plugins::PluginState;
use axum::extract::ws::{Message as AxumMsg, WebSocket};
use flate2::{Compress, Compression, FlushCompress, Status};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::sync::Arc;
use tokio_tungstenite::{client_async_tls, tungstenite::Message as TungMsg};
use tracing::{error, info, warn};
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientCompression {
    None,
    Zlib,
    Zstd,
}

/// Build upstream gateway URL stripping `compress=...` so Discord sends clean UTF-8 JSON frames.
pub fn build_upstream_gateway_url(base: &str, raw_query: Option<&str>) -> (String, ClientCompression) {
    let mut client_comp = ClientCompression::None;
    let mut kept_params: Vec<String> = Vec::new();

    if let Some(q) = raw_query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            if let Some((k, v)) = pair.split_once('=') {
                if k == "compress" {
                    if v == "zlib-stream" {
                        client_comp = ClientCompression::Zlib;
                    } else if v == "zstd-stream" {
                        client_comp = ClientCompression::Zstd;
                    }
                    continue;
                }
            }
            kept_params.push(pair.to_string());
        }
    }

    let base_trimmed = base.trim_end_matches('/');
    let url = if kept_params.is_empty() {
        format!("{}/?v=9&encoding=json", base_trimmed)
    } else {
        format!("{}/?{}", base_trimmed, kept_params.join("&"))
    };
    (url, client_comp)
}

fn zstd_compress_frame(
    encoder: &mut zstd::stream::write::Encoder<'static, Vec<u8>>,
    input: &[u8],
) -> std::io::Result<Vec<u8>> {
    use std::io::Write;
    encoder.write_all(input)?;
    encoder.flush()?;
    Ok(std::mem::take(encoder.get_mut()))
}

fn zlib_compress_frame(compressor: &mut Compress, input: &[u8]) -> Result<Vec<u8>, flate2::CompressError> {
    let mut out = Vec::with_capacity(input.len() + 64);
    let mut in_offset = 0;

    loop {
        let before_in = compressor.total_in();
        let before_out = compressor.total_out();
        let mut buf = [0u8; 8192];

        let status = compressor.compress(
            &input[in_offset..],
            &mut buf,
            FlushCompress::Sync,
        )?;

        let consumed = (compressor.total_in() - before_in) as usize;
        let produced = (compressor.total_out() - before_out) as usize;
        in_offset += consumed;
        out.extend_from_slice(&buf[..produced]);

        if in_offset >= input.len() && produced < buf.len() && status == Status::Ok {
            break;
        }
        if consumed == 0 && produced == 0 {
            break;
        }
    }

    Ok(out)
}

pub async fn handle_gateway_ws(
    client_ws: WebSocket,
    raw_query: Option<String>,
    state: Arc<PluginState>,
) {
    let cfg_snap = state.cfg();
    let (upstream_url, client_comp) =
        build_upstream_gateway_url(&cfg_snap.upstream_gateway, raw_query.as_deref());

    info!(
        "Gateway connect -> {} (client_comp={:?})",
        upstream_url, client_comp
    );

    let parsed = match Url::parse(&upstream_url) {
        Ok(u) => u,
        Err(e) => {
            error!("Invalid upstream gateway URL {}: {}", upstream_url, e);
            return;
        }
    };
    let host = parsed.host_str().unwrap_or("gateway.discord.gg");
    let port = parsed.port_or_known_default().unwrap_or(443);

    let mut proxy_conn = None;
    if state.use_upstream_proxy() {
        let connect_res = tokio::time::timeout(
            std::time::Duration::from_millis(1500),
            connect_via_http_proxy(&cfg_snap.upstream_proxy, host, port),
        )
        .await;
        match connect_res {
            Ok(Ok(tcp)) => {
                let _ = tcp.set_nodelay(true);
                match client_async_tls(&upstream_url, tcp).await {
                    Ok((conn, _)) => proxy_conn = Some(conn),
                    Err(e) => {
                        warn!("Upstream gateway TLS via proxy failed ({}), falling back to direct", e);
                        state.mark_proxy_down();
                    }
                }
            }
            _ => {
                warn!("Upstream proxy CONNECT for gateway failed/timed out, falling back to direct");
                state.mark_proxy_down();
            }
        }
    }

    let upstream_ws = match proxy_conn {
        Some(conn) => conn,
        None => {
            // Direct mode (zapret / native): resolve gateway IP via DoH bypassing hosts
            let ip = dns::resolve_a_bypass_hosts(host).await;
            let tcp = match tokio::net::TcpStream::connect((ip, port)).await {
                Ok(s) => s,
                Err(e) => {
                    error!("Direct gateway TCP connect ({}:{}) failed: {}", ip, port, e);
                    return;
                }
            };
            let _ = tcp.set_nodelay(true);
            match client_async_tls(&upstream_url, tcp).await {
                Ok((conn, _)) => conn,
                Err(e) => {
                    error!("Direct gateway TLS handshake failed: {}", e);
                    return;
                }
            }
        }
    };

    let (mut client_tx, mut client_rx) = client_ws.split();
    let (mut up_tx, mut up_rx) = upstream_ws.split();

    // Client -> Discord
    let state_c2s = state.clone();
    let c2s = tokio::spawn(async move {
        while let Some(Ok(msg)) = client_rx.next().await {
            let fwd = match msg {
                AxumMsg::Text(t) => {
                    let out = if state_c2s.cfg().plugins.show_hidden_channels {
                        if let Ok(mut json) = serde_json::from_str::<Value>(&t) {
                            if json.get("op").and_then(|v| v.as_u64()) == Some(2) {
                                if let Some(cs) = json.pointer_mut("/d/client_state") {
                                    if let Some(obj) = cs.as_object_mut() {
                                        obj.insert("guild_versions".into(), serde_json::json!({}));
                                        info!("ShowHiddenChannels: cleared IDENTIFY guild_versions to force full channel list");
                                    }
                                }
                                json.to_string()
                            } else {
                                t
                            }
                        } else {
                            t
                        }
                    } else {
                        t
                    };
                    TungMsg::Text(out)
                }
                AxumMsg::Binary(b) => TungMsg::Binary(b),
                AxumMsg::Ping(p) => TungMsg::Ping(p),
                AxumMsg::Pong(p) => TungMsg::Pong(p),
                AxumMsg::Close(_) => {
                    let _ = up_tx.send(TungMsg::Close(None)).await;
                    break;
                }
            };
            if up_tx.send(fwd).await.is_err() {
                break;
            }
        }
    });

    // Discord -> Client (with plugin pipeline + optional zlib-stream / zstd-stream compression)
    let state_s2c = state.clone();
    let s2c = tokio::spawn(async move {
        let mut zlib_comp = Compress::new(Compression::fast(), true);
        let mut zstd_comp = zstd::stream::write::Encoder::new(Vec::new(), 1).ok();

        while let Some(Ok(msg)) = up_rx.next().await {
            match msg {
                TungMsg::Text(text) => {
                    let out_text = if PluginState::needs_gateway_processing(&text) {
                        match serde_json::from_str::<Value>(&text) {
                            Ok(json) => match state_s2c.process_gateway_event(json).await {
                                Some(modified) => modified.to_string(),
                                None => continue, // dropped by plugin (e.g. MessageLogger)
                            },
                            Err(_) => text,
                        }
                    } else {
                        text
                    };

                    let frame = match client_comp {
                        ClientCompression::Zlib => {
                            match zlib_compress_frame(&mut zlib_comp, out_text.as_bytes()) {
                                Ok(compressed) => AxumMsg::Binary(compressed),
                                Err(e) => {
                                    warn!("zlib-stream compress error: {}", e);
                                    break;
                                }
                            }
                        }
                        ClientCompression::Zstd => match zstd_comp.as_mut() {
                            Some(enc) => match zstd_compress_frame(enc, out_text.as_bytes()) {
                                Ok(compressed) => AxumMsg::Binary(compressed),
                                Err(e) => {
                                    warn!("zstd-stream compress error: {}", e);
                                    break;
                                }
                            },
                            None => {
                                warn!("zstd encoder unavailable");
                                break;
                            }
                        },
                        ClientCompression::None => AxumMsg::Text(out_text),
                    };

                    if client_tx.send(frame).await.is_err() {
                        break;
                    }
                }
                TungMsg::Binary(b) => {
                    if client_tx.send(AxumMsg::Binary(b)).await.is_err() {
                        break;
                    }
                }
                TungMsg::Ping(p) => {
                    let _ = client_tx.send(AxumMsg::Ping(p)).await;
                }
                TungMsg::Pong(p) => {
                    let _ = client_tx.send(AxumMsg::Pong(p)).await;
                }
                TungMsg::Close(_) => {
                    let _ = client_tx.send(AxumMsg::Close(None)).await;
                    break;
                }
                _ => {}
            }
        }
    });

    let _ = tokio::join!(c2s, s2c);
    info!("Gateway session closed");
}
