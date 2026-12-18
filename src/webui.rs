use crate::config::Config;
use crate::plugins::PluginState;
use crate::setup;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use axum::routing::{get, post};
use axum::{Json, Router};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

pub const UI_PORT: u16 = 18899;

#[derive(Clone)]
pub struct UiState {
    pub plugins: Arc<PluginState>,
    pub config_path: PathBuf,
}

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="ru">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>PhoenixMod — Настройки</title>
<style>
  :root {
    --bg: #111214; --card: #1e1f22; --card-hover: #26282c; --border: #2b2d31;
    --text: #f2f3f5; --muted: #949ba4; --brand: #5865f2; --brand-h: #4752c4;
    --green: #23a55a; --danger: #da373c; --danger-h: #a1282c;
  }
  * { box-sizing: border-box; font-family: "Segoe UI", system-ui, -apple-system, sans-serif; }
  body { margin: 0; background: var(--bg); color: var(--text); padding: 18px; user-select: none; }
  .header { display: flex; align-items: center; justify-content: space-between; margin-bottom: 14px; }
  .title { font-size: 18px; font-weight: 700; display: flex; align-items: center; gap: 10px; }
  .dot { width: 10px; height: 10px; border-radius: 50%; background: var(--green); box-shadow: 0 0 8px var(--green); }
  .badge { font-size: 11px; color: var(--muted); background: var(--card); padding: 3px 8px; border-radius: 99px; border: 1px solid var(--border); }
  .section { font-size: 11px; font-weight: 700; letter-spacing: .06em; text-transform: uppercase; color: var(--muted); margin: 16px 0 8px; }
  .list { display: flex; flex-direction: column; gap: 6px; }
  .row { display: flex; align-items: center; justify-content: space-between; gap: 12px; background: var(--card); border: 1px solid var(--border); border-radius: 8px; padding: 10px 12px; transition: background .12s; }
  .row:hover { background: var(--card-hover); }
  .row-info { min-width: 0; }
  .row-name { font-size: 14px; font-weight: 600; }
  .row-desc { font-size: 12px; color: var(--muted); margin-top: 2px; }
  .switch { position: relative; width: 40px; height: 22px; flex-shrink: 0; cursor: pointer; }
  .switch input { opacity: 0; width: 0; height: 0; }
  .slider { position: absolute; inset: 0; background: #4e5058; border-radius: 99px; transition: .15s; }
  .slider:before { content: ""; position: absolute; height: 16px; width: 16px; left: 3px; bottom: 3px; background: #fff; border-radius: 50%; transition: .15s; }
  input:checked + .slider { background: var(--green); }
  input:checked + .slider:before { transform: translateX(18px); }
  .grid { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; }
  .field { background: var(--card); border: 1px solid var(--border); border-radius: 8px; padding: 8px 10px; }
  .field label { display: block; font-size: 11px; color: var(--muted); margin-bottom: 4px; }
  .field input { width: 100%; background: var(--bg); color: var(--text); border: 1px solid var(--border); border-radius: 5px; padding: 6px 8px; font-size: 13px; outline: none; }
  .field input:focus { border-color: var(--brand); }
  .actions { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; margin-top: 14px; }
  button { border: 0; border-radius: 7px; padding: 9px 12px; font-size: 13px; font-weight: 600; cursor: pointer; color: #fff; background: var(--card); border: 1px solid var(--border); transition: .12s; }
  button:hover { background: var(--card-hover); }
  button.primary { background: var(--brand); border-color: var(--brand); }
  button.primary:hover { background: var(--brand-h); }
  button.danger { background: var(--danger); border-color: var(--danger); }
  button.danger:hover { background: var(--danger-h); }
  .toast { position: fixed; bottom: 14px; right: 14px; background: var(--green); color: #fff; font-size: 12px; font-weight: 600; padding: 7px 12px; border-radius: 6px; opacity: 0; transform: translateY(8px); transition: .18s; pointer-events: none; }
  .toast.show { opacity: 1; transform: translateY(0); }
</style>
</head>
<body>
  <div class="header">
    <div class="title"><span class="dot"></span>PhoenixMod</div>
    <span class="badge">127.0.0.1:443 • LIVE</span>
  </div>

  <div class="section">Плагины (применяются сразу без перезапуска)</div>
  <div class="list" id="plugins"></div>

  <div class="section">Параметры прокси и FakeNitro</div>
  <div class="grid">
    <div class="field" style="grid-column: span 2;">
      <label>Upstream Proxy (опционально, например http://127.0.0.1:7890 или пусто для прямого подключения)</label>
      <input id="upstream_proxy" placeholder="оставь пустым для прямого подключения" />
    </div>
    <div class="field">
      <label>FakeNitro Emoji Size (px)</label>
      <input id="emoji_size" type="number" min="16" max="128" />
    </div>
    <div class="field">
      <label>FakeNitro Sticker Size (px)</label>
      <input id="sticker_size" type="number" min="64" max="320" />
    </div>
  </div>

  <div class="actions">
    <button class="primary" onclick="post('/api/restart-discord', 'Discord перезапускается...')">Перезапустить Discord</button>
    <button onclick="post('/api/open-log?kind=messages', 'Лог удалённых открыт')">Лог удалённых</button>
    <button onclick="post('/api/open-log?kind=relationships', 'Лог событий открыт')">Лог друзей/серверов</button>
    <button class="danger" onclick="if(confirm('Удалить автозапуск, очистить hosts и закрыть PhoenixMod?')) post('/api/uninstall', 'Откат выполнен, закрытие...')">Полный откат и выход</button>
  </div>

  <div class="toast" id="toast">Сохранено</div>

<script>
const PLUGINS = [
  ['fake_nitro', 'FakeNitro', 'Внешние/анимированные эмодзи и стикеры через CDN + разблокировка пикера'],
  ['message_logger', 'MessageLogger', 'Хронология правок + удалённые сообщения в чате и deleted_messages.jsonl'],
  ['show_me_your_name', 'ShowMeYourName', 'Показывает (@username) рядом с отображаемым ником'],
  ['show_hidden_channels', 'ShowHiddenChannels', 'Открывает скрытые каналы и заглушку «Нет доступа» (нужен рестарт Discord)'],
  ['no_track', 'NoTrack', 'Блокирует телеметрию /science, /metrics, /sentry'],
  ['silent_typing', 'SilentTyping', 'Скрывает статус «печатает...»'],
  ['no_reply_mention', 'NoReplyMention', 'Выключает авто-пинг при ответе на сообщение'],
  ['fix_embeds', 'FixEmbeds', 'Автозамена X/Twitter, TikTok, Instagram, Reddit для нормального превью видео'],
  ['clear_urls', 'ClearURLs', 'Вырезает трекеры utm_*, si, igsh, fbclid из отправляемых ссылок'],
  ['relationship_notifier', 'RelationshipNotifier', 'Windows-уведомление + лог при удалении из друзей / кике с сервера'],
  ['anonymise_file_names', 'AnonymiseFileNames', 'Рандомит имена загружаемых файлов и скриншотов'],
  ['white_nicknames', 'ReadableRoleColors', 'Оставляет цветные ники, а слишком тёмные/чёрные роли на тёмной теме меняет на белые (рестарт Discord)']
];

let cfg = null;
function toast(msg) {
  const t = document.getElementById('toast');
  t.textContent = msg;
  t.classList.add('show');
  clearTimeout(window._tt);
  window._tt = setTimeout(() => t.classList.remove('show'), 1400);
}

async function load() {
  cfg = await (await fetch('/api/config')).json();
  const list = document.getElementById('plugins');
  list.innerHTML = '';
  for (const [key, name, desc] of PLUGINS) {
    const row = document.createElement('div');
    row.className = 'row';
    row.innerHTML = `<div class="row-info"><div class="row-name">${name}</div><div class="row-desc">${desc}</div></div>
      <label class="switch"><input type="checkbox" ${cfg.plugins[key] ? 'checked' : ''} data-key="${key}"><span class="slider"></span></label>`;
    row.querySelector('input').addEventListener('change', (e) => {
      cfg.plugins[key] = e.target.checked;
      save();
    });
    list.appendChild(row);
  }
  document.getElementById('upstream_proxy').value = cfg.upstream_proxy || '';
  document.getElementById('emoji_size').value = cfg.fake_nitro.emoji_size || 48;
  document.getElementById('sticker_size').value = cfg.fake_nitro.sticker_size || 160;
}

for (const id of ['upstream_proxy', 'emoji_size', 'sticker_size']) {
  document.getElementById(id).addEventListener('change', () => {
    if (!cfg) return;
    cfg.upstream_proxy = document.getElementById('upstream_proxy').value.trim();
    cfg.fake_nitro.emoji_size = parseInt(document.getElementById('emoji_size').value, 10) || 48;
    cfg.fake_nitro.sticker_size = parseInt(document.getElementById('sticker_size').value, 10) || 160;
    save();
  });
}

async function save() {
  const res = await fetch('/api/config', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(cfg)
  });
  if (res.ok) toast('Сохранено');
}

async function post(url, msg) {
  await fetch(url, { method: 'POST' });
  toast(msg);
}

load();
</script>
</body>
</html>
"#;

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn get_config(State(st): State<UiState>) -> Json<Config> {
    Json((*st.plugins.cfg()).clone())
}

async fn set_config(State(st): State<UiState>, Json(new_cfg): Json<Config>) -> impl IntoResponse {
    st.plugins.update_config(new_cfg.clone());
    if let Ok(serialized) = toml::to_string_pretty(&new_cfg) {
        let _ = std::fs::write(&st.config_path, serialized);
    }
    StatusCode::OK
}

async fn restart_discord() -> impl IntoResponse {
    std::thread::spawn(|| setup::launch_or_restart_discord(true));
    StatusCode::OK
}

#[derive(serde::Deserialize)]
struct OpenLogQuery {
    kind: Option<String>,
}

async fn open_log(
    State(st): State<UiState>,
    axum::extract::Query(q): axum::extract::Query<OpenLogQuery>,
) -> impl IntoResponse {
    let path = match q.kind.as_deref() {
        Some("relationships") => PathBuf::from("relationships.jsonl"),
        _ => PathBuf::from(&st.plugins.cfg().message_logger.log_file),
    };
    if !path.exists() {
        let _ = std::fs::write(&path, "");
    }
    let _ = Command::new("cmd")
        .creation_flags(setup::CREATE_NO_WINDOW)
        .args(["/C", "start", "", &path.to_string_lossy()])
        .spawn();
    StatusCode::OK
}

async fn uninstall() -> impl IntoResponse {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(200));
        setup::full_uninstall();
        std::process::exit(0);
    });
    StatusCode::OK
}

async fn serve_media(
    axum::extract::Path(file): axum::extract::Path<String>,
) -> impl IntoResponse {
    if let Some((bytes, ct)) = crate::plugins::read_cached_media(&file) {
        (
            StatusCode::OK,
            [
                (axum::http::header::CONTENT_TYPE, ct),
                (axum::http::header::CACHE_CONTROL, "public, max-age=31536000"),
            ],
            bytes,
        )
            .into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

pub async fn serve_ui(state: UiState) {
    let app = Router::new()
        .route("/", get(index))
        .route("/media/:file", get(serve_media))
        .route("/api/config", get(get_config).post(set_config))
        .route("/api/restart-discord", post(restart_discord))
        .route("/api/open-log", post(open_log))
        .route("/api/uninstall", post(uninstall))
        .with_state(state);

    let addr = format!("127.0.0.1:{}", UI_PORT);
    if let Ok(listener) = tokio::net::TcpListener::bind(&addr).await {
        let _ = axum::serve(listener, app).await;
    }
}
