#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod dns;
mod gateway;
mod mitm;
mod plugins;
mod rest;
mod setup;
mod tray;
mod webui;

use axum::body::Body;
use axum::extract::{FromRequestParts, State, WebSocketUpgrade};
use axum::http::{Request, Response};
use axum::response::IntoResponse;
use axum::Router;
use config::Config;
use plugins::PluginState;
use reqwest::Client;
use std::path::Path;
use std::sync::Arc;
use tracing::info;

async fn proxy_entry(
    State(state): State<Arc<PluginState>>,
    req: Request<Body>,
) -> Response<Body> {
    let is_ws = req
        .headers()
        .get("upgrade")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false);

    if is_ws {
        let raw_query = req.uri().query().map(str::to_string);
        let (mut parts, _body) = req.into_parts();
        match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(ws) => ws
                .on_upgrade(move |socket| gateway::handle_gateway_ws(socket, raw_query, state))
                .into_response(),
            Err(e) => e.into_response(),
        }
    } else {
        rest::handle_rest(req, state).await
    }
}

fn set_project_workdir() {
    if Path::new("config.toml").exists() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent();
        for _ in 0..4 {
            if let Some(d) = dir {
                if d.join("config.toml").exists() {
                    let _ = std::env::set_current_dir(d);
                    return;
                }
                dir = d.parent();
            }
        }
        if let Some(d) = exe.parent() {
            let _ = std::env::set_current_dir(d);
        }
    }
}

fn main() {
    set_project_workdir();

    let args: Vec<String> = std::env::args().collect();
    let is_uninstall = args.iter().any(|a| a == "--uninstall");
    let is_autostart = args.iter().any(|a| a == "--autostart");
    let no_launch = args.iter().any(|a| a == "--no-launch");

    if is_uninstall {
        setup::full_uninstall();
        return;
    }

    if std::env::var_os("RUST_LOG").is_some() {
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .init();
    }

    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let config_path = Path::new("config.toml").to_path_buf();
    let cfg = Config::load_or_create(&config_path);
    let listen_addr = cfg.listen_addr.clone();

    // If another phoenix_mod is already running on 443, just pop open its settings GUI!
    let std_listener = match std::net::TcpListener::bind(&listen_addr) {
        Ok(l) => {
            let _ = l.set_nonblocking(true);
            l
        }
        Err(_) => {
            if !is_autostart {
                setup::open_settings_gui(webui::UI_PORT);
            }
            return;
        }
    };

    let ca = mitm::CertAuthority::load_or_create(Path::new("certs"));

    // Standalone zero-script setup (cached after first run -> 0 subprocesses on normal starts)
    setup::ensure_root_ca(Path::new("certs/ca_cert.pem"));
    setup::ensure_windows_integration();
    setup::ensure_proxy_override();
    setup::ensure_phoenix_default_launcher();
    setup::ensure_hosts();

    info!("phoenix_mod starting on http://{}", listen_addr);
    info!(
        "plugins: NoTrack={} MessageLogger={} ShowMeYourName={} ShowHiddenChannels={} FakeNitro={}",
        cfg.plugins.no_track,
        cfg.plugins.message_logger,
        cfg.plugins.show_me_your_name,
        cfg.plugins.show_hidden_channels,
        cfg.plugins.fake_nitro
    );

    let upstream_proxy = Arc::new(cfg.upstream_proxy.clone());
    let mut http_builder = Client::builder()
        .gzip(true)
        .brotli(true)
        .deflate(true)
        .tcp_nodelay(true)
        .pool_max_idle_per_host(8);
    if !cfg.upstream_proxy.trim().is_empty() {
        info!("Chaining upstream traffic through {}", cfg.upstream_proxy);
        http_builder = http_builder.proxy(
            reqwest::Proxy::all(&cfg.upstream_proxy).expect("invalid upstream_proxy URL"),
        );
    } else {
        // Direct mode: bypass Windows `hosts` via DoH so discord.com never loops to 127.0.0.1
        let tmp_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tmp rt");
        let discord_ip = tmp_rt.block_on(dns::resolve_a_bypass_hosts("discord.com"));
        info!("Direct mode: resolved discord.com -> {} via DoH", discord_ip);
        http_builder = http_builder
            .no_proxy()
            .resolve("discord.com", std::net::SocketAddr::new(discord_ip, 443));
    }
    let http = http_builder.build().expect("failed to build reqwest client");

    let state = PluginState::new(cfg, http);

    // Run lightweight 2-worker Tokio proxy runtime so REST channel loads never block behind Gateway
    let state_bg = state.clone();
    let watch_path = config_path.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to build tokio runtime");
        rt.block_on(async move {
            let ui_state = webui::UiState {
                plugins: state_bg.clone(),
                config_path: watch_path.clone(),
            };
            tokio::spawn(webui::serve_ui(ui_state));

            // Keep WinINET ProxyOverride intact if a VPN client overwrites it after boot/reconnect
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    setup::ensure_proxy_override();
                }
            });

            let state_watch = state_bg.clone();
            tokio::spawn(async move {
                let mut last_mod = std::fs::metadata(&watch_path)
                    .and_then(|m| m.modified())
                    .ok();
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    let cur_mod = std::fs::metadata(&watch_path)
                        .and_then(|m| m.modified())
                        .ok();
                    if cur_mod.is_some() && cur_mod != last_mod {
                        last_mod = cur_mod;
                        match std::fs::read_to_string(&watch_path) {
                            Ok(raw) => match toml::from_str::<Config>(&raw) {
                                Ok(new_cfg) => {
                                    info!(
                                        "Hot-reloaded config.toml -> NoTrack={} MessageLogger={} ShowMeYourName={} ShowHiddenChannels={} FakeNitro={}",
                                        new_cfg.plugins.no_track,
                                        new_cfg.plugins.message_logger,
                                        new_cfg.plugins.show_me_your_name,
                                        new_cfg.plugins.show_hidden_channels,
                                        new_cfg.plugins.fake_nitro
                                    );
                                    state_watch.update_config(new_cfg);
                                }
                                Err(e) => tracing::warn!(
                                    "config.toml reload parse error (keeping previous): {}",
                                    e
                                ),
                            },
                            Err(e) => tracing::warn!("config.toml read error: {}", e),
                        }
                    }
                }
            });

            let app = Router::new()
                .fallback(proxy_entry)
                .with_state(state_bg);

            let listener = tokio::net::TcpListener::from_std(std_listener)
                .expect("failed to wrap TcpListener");

            loop {
                match listener.accept().await {
                    Ok((stream, _addr)) => {
                        let ca_c = ca.clone();
                        let app_c = app.clone();
                        let up_c = upstream_proxy.clone();
                        tokio::spawn(mitm::serve_connection(stream, ca_c, app_c, up_c));
                    }
                    Err(e) => tracing::warn!("accept error: {}", e),
                }
            }
        });
    });

    // If launched manually (double-clicked), auto-launch Discord Phoenix (unless --no-launch)
    if !is_autostart && !no_launch {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            setup::launch_or_restart_discord(true);
        });
    }

    // Run native Win32 tray icon + menu loop on main thread
    tray::run_tray(state, config_path);
}
