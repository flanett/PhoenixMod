use crate::config::Config;
use chrono::Utc;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use tokio::sync::Mutex;
use tracing::{info, warn};
use url::Url;

const ADMINISTRATOR_BIT: u64 = 1 << 3; // 0x8
const VIEW_CHANNEL_BIT: u64 = 1 << 10; // 0x400
const SEND_MESSAGES_BIT: u64 = 1 << 11; // 0x800
const READ_HISTORY_BIT: u64 = 1 << 16; // 0x10000
const CONNECT_BIT: u64 = 1 << 20; // 0x100000
const MAX_CACHED_MESSAGES: usize = 400;
const MAX_CACHED_MEDIA_BYTES: u64 = 15 * 1024 * 1024;
const MAX_CACHED_MEDIA_FILES: usize = 300;
pub const MEDIA_CACHE_DIR: &str = "cached_media";

static MEDIA_SAVES: AtomicU64 = AtomicU64::new(0);

fn sanitize_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(32)
        .collect()
}

pub fn media_cache_key(msg_id: &str, att_id: &str, filename: &str) -> String {
    let ext = filename
        .rsplit('.')
        .next()
        .filter(|e| e.len() <= 6 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_else(|| "bin".to_string());
    format!("{}_{}.{}", sanitize_token(msg_id), sanitize_token(att_id), ext)
}

pub fn content_type_for_name(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

pub fn read_cached_media(name: &str) -> Option<(Vec<u8>, &'static str)> {
    if name.is_empty()
        || name.contains("..")
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
    {
        return None;
    }
    let path = std::path::Path::new(MEDIA_CACHE_DIR).join(name);
    let bytes = std::fs::read(path).ok()?;
    Some((bytes, content_type_for_name(name)))
}

fn is_image_attachment(att: &Value) -> bool {
    if let Some(ct) = att.get("content_type").and_then(|v| v.as_str()) {
        if ct.to_ascii_lowercase().starts_with("image/") {
            return true;
        }
    }
    if let Some(fname) = att.get("filename").and_then(|v| v.as_str()) {
        let lower = fname.to_ascii_lowercase();
        return lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".gif")
            || lower.ends_with(".webp")
            || lower.ends_with(".bmp")
            || lower.ends_with(".avif");
    }
    false
}

fn is_cacheable_attachment(att: &Value) -> bool {
    let size = att.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
    if size > MAX_CACHED_MEDIA_BYTES {
        return false;
    }
    if is_image_attachment(att) {
        return true;
    }
    if let Some(ct) = att.get("content_type").and_then(|v| v.as_str()) {
        if ct.to_ascii_lowercase().starts_with("video/") {
            return true;
        }
    }
    false
}

fn prune_media_cache_dir() {
    let Ok(entries) = std::fs::read_dir(MEDIA_CACHE_DIR) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.is_file() {
                let mt = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                Some((mt, p))
            } else {
                None
            }
        })
        .collect();
    if files.len() <= MAX_CACHED_MEDIA_FILES {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let remove_n = files.len() - MAX_CACHED_MEDIA_FILES;
    for (_, p) in files.into_iter().take(remove_n) {
        let _ = std::fs::remove_file(p);
    }
}

#[derive(Debug, Clone)]
pub struct CachedMessage {
    pub author: String,
    pub author_id: String,
    pub channel_id: String,
    pub content: String,
    pub attachments: Vec<String>,
    pub edit_history: Vec<(String, String)>,
    pub raw: Value,
}

#[derive(Default)]
pub struct RelationshipCache {
    pub friends: HashMap<String, String>,
    pub guilds: HashMap<String, String>,
    pub group_dms: HashMap<String, String>,
}

pub struct PluginState {
    pub config: RwLock<Arc<Config>>,
    pub http_direct: Client,
    pub http_proxy: Option<Client>,
    pub proxy_alive: AtomicBool,
    pub msg_cache: Mutex<MessageCache>,
    pub nitro_cache: Mutex<NitroCache>,
    pub my_user_id: Mutex<Option<String>>,
    pub hidden_channels: Mutex<HashSet<String>>,
    pub rel_cache: Mutex<RelationshipCache>,
}

#[derive(Default)]
pub struct NitroCache {
    pub channel_to_guild: HashMap<String, String>,
    pub guild_emojis: HashMap<String, HashSet<String>>,
    pub guild_stickers: HashMap<String, HashSet<String>>,
    pub sticker_formats: HashMap<String, u64>,
}

pub struct MessageCache {
    map: HashMap<String, CachedMessage>,
    order: VecDeque<String>,
    deleted_by_channel: HashMap<String, Vec<Value>>,
}

impl MessageCache {
    pub fn new() -> Self {
        Self {
            map: HashMap::with_capacity(1024),
            order: VecDeque::with_capacity(1024),
            deleted_by_channel: HashMap::new(),
        }
    }

    pub fn insert(&mut self, id: String, msg: CachedMessage) {
        if !self.map.contains_key(&id) {
            if self.order.len() >= MAX_CACHED_MESSAGES {
                if let Some(old_id) = self.order.pop_front() {
                    self.map.remove(&old_id);
                }
            }
            self.order.push_back(id.clone());
        }
        self.map.insert(id, msg);
    }

    pub fn get(&self, id: &str) -> Option<&CachedMessage> {
        self.map.get(id)
    }

    pub fn record_deleted(&mut self, channel_id: String, msg: Value) {
        let entry = self.deleted_by_channel.entry(channel_id).or_default();
        if let Some(id) = msg.get("id").and_then(|v| v.as_str()) {
            entry.retain(|m| m.get("id").and_then(|v| v.as_str()) != Some(id));
        }
        entry.push(msg);
        if entry.len() > 50 {
            entry.remove(0);
        }
    }

    pub fn get_deleted_for_channel(&self, channel_id: &str) -> Vec<Value> {
        self.deleted_by_channel
            .get(channel_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn dismiss_deleted(&mut self, channel_id: &str, msg_id: &str) -> bool {
        if let Some(list) = self.deleted_by_channel.get_mut(channel_id) {
            let before = list.len();
            list.retain(|m| m.get("id").and_then(|v| v.as_str()) != Some(msg_id));
            return list.len() != before;
        }
        false
    }

    pub fn clear_deleted_for_channel(&mut self, channel_id: &str) -> usize {
        self.deleted_by_channel
            .remove(channel_id)
            .map(|v| v.len())
            .unwrap_or(0)
    }
}

impl PluginState {
    pub fn new(
        config: Config,
        http_direct: Client,
        http_proxy: Option<Client>,
        proxy_alive: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            config: RwLock::new(Arc::new(config)),
            http_direct,
            http_proxy,
            proxy_alive: AtomicBool::new(proxy_alive),
            msg_cache: Mutex::new(MessageCache::new()),
            nitro_cache: Mutex::new(NitroCache::default()),
            my_user_id: Mutex::new(None),
            hidden_channels: Mutex::new(HashSet::new()),
            rel_cache: Mutex::new(RelationshipCache::default()),
        })
    }

    #[inline]
    pub fn use_upstream_proxy(&self) -> bool {
        self.http_proxy.is_some() && self.proxy_alive.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn http_client(&self) -> &Client {
        if self.use_upstream_proxy() {
            self.http_proxy.as_ref().unwrap()
        } else {
            &self.http_direct
        }
    }

    #[inline]
    pub fn mark_proxy_down(&self) {
        self.proxy_alive.store(false, Ordering::Relaxed);
    }

    /// If user clicks a hidden channel, return a local "No Access" message array instead of hitting Discord (403)
    pub async fn try_hidden_channel_lock_screen(&self, path: &str) -> Option<String> {
        if !self.cfg().plugins.show_hidden_channels || !path.contains("/messages") {
            return None;
        }
        let ch_id = path
            .split("/channels/")
            .nth(1)
            .and_then(|s| s.split('/').next())?;
        if !self.hidden_channels.lock().await.contains(ch_id) {
            return None;
        }
        let payload = json!([{
            "id": ch_id,
            "type": 0,
            "channel_id": ch_id,
            "content": "",
            "timestamp": "2026-01-01T00:00:00.000000+00:00",
            "edited_timestamp": null,
            "tts": false,
            "mention_everyone": false,
            "mentions": [],
            "mention_roles": [],
            "attachments": [],
            "embeds": [{
                "type": "rich",
                "color": 0xED4245u32,
                "title": "🔒 Нет доступа",
                "description": "Этот канал скрыт правами сервера. История сообщений недоступна."
            }],
            "pinned": false,
            "flags": 0,
            "author": {
                "id": "1",
                "username": "PhoenixMod",
                "global_name": "PhoenixMod",
                "discriminator": "0",
                "avatar": null,
                "bot": true
            }
        }]);
        Some(payload.to_string())
    }

    /// Zero-allocation config snapshot (Arc clone only)
    #[inline]
    pub fn cfg(&self) -> Arc<Config> {
        Arc::clone(&self.config.read().unwrap())
    }

    pub fn update_config(&self, new_cfg: Config) {
        *self.config.write().unwrap() = Arc::new(new_cfg);
    }

    /// Fast pre-filter: skip JSON parse/serialize for Gateway events no plugin touches
    #[inline]
    pub fn needs_gateway_processing(raw: &str) -> bool {
        raw.contains("\"t\":\"READY\"")
            || raw.contains("\"t\":\"USER_UPDATE\"")
            || raw.contains("\"t\":\"MESSAGE_CREATE\"")
            || raw.contains("\"t\":\"MESSAGE_UPDATE\"")
            || raw.contains("\"t\":\"MESSAGE_DELETE\"")
            || raw.contains("\"t\":\"MESSAGE_DELETE_BULK\"")
            || raw.contains("\"t\":\"GUILD_CREATE\"")
            || raw.contains("\"t\":\"GUILD_DELETE\"")
            || raw.contains("\"t\":\"GUILD_EMOJIS_UPDATE\"")
            || raw.contains("\"t\":\"GUILD_STICKERS_UPDATE\"")
            || raw.contains("\"t\":\"GUILD_MEMBER_ADD\"")
            || raw.contains("\"t\":\"GUILD_MEMBER_UPDATE\"")
            || raw.contains("\"t\":\"GUILD_MEMBER_LIST_UPDATE\"")
            || raw.contains("\"t\":\"GUILD_MEMBERS_CHUNK\"")
            || raw.contains("\"t\":\"GUILD_ROLE_CREATE\"")
            || raw.contains("\"t\":\"GUILD_ROLE_UPDATE\"")
            || raw.contains("\"t\":\"CHANNEL_CREATE\"")
            || raw.contains("\"t\":\"CHANNEL_UPDATE\"")
            || raw.contains("\"t\":\"CHANNEL_DELETE\"")
            || raw.contains("\"t\":\"RELATIONSHIP_ADD\"")
            || raw.contains("\"t\":\"RELATIONSHIP_REMOVE\"")
    }

    /// Fast pre-filter: skip JSON parse/serialize for REST responses no plugin touches
    #[inline]
    pub fn needs_rest_response_processing(path: &str) -> bool {
        path.ends_with("/users/@me") || path.contains("/messages") || path.contains("/profile")
    }

    /// If user clicks Delete on a logged deleted message, remove it from cache and return true (proxy responds 204)
    pub async fn try_dismiss_deleted_message(&self, path: &str) -> bool {
        if !self.cfg().plugins.message_logger {
            return false;
        }
        let Some(after_ch) = path.split("/channels/").nth(1) else {
            return false;
        };
        let parts: Vec<&str> = after_ch.split('/').collect();
        if parts.len() < 3 || parts[1] != "messages" {
            return false;
        }
        let ch_id = parts[0];
        let msg_id = parts[2].split('?').next().unwrap_or(parts[2]);
        let dismissed = self.msg_cache.lock().await.dismiss_deleted(ch_id, msg_id);
        if dismissed {
            info!("MessageLogger: dismissed deleted msg {} in channel {}", msg_id, ch_id);
        }
        dismissed
    }

    /// Local !clearlog command: clears logged deleted messages for channel without sending to Discord
    pub async fn try_handle_clearlog_command(&self, path: &str, body: &Value) -> bool {
        if !self.cfg().plugins.message_logger {
            return false;
        }
        let is_cmd = body
            .get("content")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().eq_ignore_ascii_case("!clearlog"))
            .unwrap_or(false);
        if !is_cmd {
            return false;
        }
        if let Some(ch_id) = path
            .split("/channels/")
            .nth(1)
            .and_then(|s| s.split('/').next())
        {
            let removed = self.msg_cache.lock().await.clear_deleted_for_channel(ch_id);
            info!("MessageLogger: !clearlog cleared {} deleted msg(s) in channel {}", removed, ch_id);
        }
        true
    }

    /// SilentTyping: block POST /channels/*/typing
    pub fn is_typing_blocked(&self, path: &str) -> bool {
        if !self.cfg().plugins.silent_typing {
            return false;
        }
        let clean = path.split('?').next().unwrap_or(path);
        clean.contains("/channels/") && clean.ends_with("/typing")
    }

    /// Combined outgoing message plugins: NoReplyMention + ClearURLs + FixEmbeds + FakeNitro
    pub async fn apply_outgoing_message_plugins(
        &self,
        path: &str,
        is_post: bool,
        body: &mut Value,
    ) {
        let cfg = self.cfg();
        if is_post && cfg.plugins.no_reply_mention && body.get("message_reference").is_some() {
            let am = body
                .as_object_mut()
                .map(|obj| {
                    obj.entry("allowed_mentions".to_string())
                        .or_insert_with(|| json!({}))
                });
            if let Some(am_obj) = am.and_then(|v| v.as_object_mut()) {
                am_obj.insert("replied_user".into(), Value::Bool(false));
            }
        }

        if cfg.plugins.clear_urls || cfg.plugins.fix_embeds {
            if let Some(content) = body
                .get("content")
                .and_then(|v| v.as_str())
                .map(str::to_string)
            {
                let rewritten = transform_urls_in_text(
                    &content,
                    cfg.plugins.clear_urls,
                    cfg.plugins.fix_embeds,
                );
                if rewritten != content {
                    body["content"] = Value::String(rewritten);
                }
            }
        }

        self.apply_fake_nitro_outgoing(path, body).await;
    }

    /// AnonymiseFileNames: randomize attachment filenames while preserving extensions
    pub fn apply_anonymise_filenames(&self, body: &mut Value) {
        if !self.cfg().plugins.anonymise_file_names {
            return;
        }
        for key in ["files", "attachments"] {
            if let Some(arr) = body.get_mut(key).and_then(|v| v.as_array_mut()) {
                for item in arr.iter_mut() {
                    if let Some(fname) = item
                        .get("filename")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                    {
                        item["filename"] = Value::String(random_filename(&fname));
                    }
                }
            }
        }
    }

    fn append_relationship_log(&self, event: &str, detail: &str, id: &str) {
        let line = json!({
            "ts": Utc::now().to_rfc3339(),
            "event": event,
            "id": id,
            "detail": detail,
        });
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open("relationships.jsonl")
        {
            let _ = writeln!(f, "{}", line);
        }
        notify_windows("PhoenixMod • RelationshipNotifier", detail);
    }

    /// NoTrack: block analytics/telemetry endpoints
    pub fn is_tracking_path(&self, path: &str) -> bool {
        if !self.cfg().plugins.no_track {
            return false;
        }
        let lower = path.to_ascii_lowercase();
        lower.ends_with("/science")
            || lower.contains("/science?")
            || lower.ends_with("/metrics")
            || lower.contains("/metrics?")
            || lower.contains("/sentry")
            || lower.contains("/track")
    }

    fn extract_cached_message(msg: &Value) -> Option<(String, CachedMessage)> {
        let id = msg.get("id").and_then(|v| v.as_str())?.to_string();
        let channel_id = msg
            .get("channel_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let content = msg
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let username = msg
            .pointer("/author/username")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let global_name = msg
            .pointer("/author/global_name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(username));
        let author = match global_name {
            Some(gn) if !gn.contains(&format!("(@{})", username)) => {
                format!("{} (@{})", gn, username)
            }
            Some(gn) => gn.to_string(),
            None => format!("@{}", username),
        };
        let author_id = msg
            .pointer("/author/id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let attachments: Vec<String> = msg
            .get("attachments")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        let url = a.get("url").and_then(|v| v.as_str())?;
                        let name = a.get("filename").and_then(|v| v.as_str()).unwrap_or("file");
                        Some(format!("[{}]({})", name, url))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some((
            id,
            CachedMessage {
                author,
                author_id,
                channel_id,
                content,
                attachments,
                edit_history: Vec::new(),
                raw: msg.clone(),
            },
        ))
    }

    fn spawn_cache_attachments(&self, msg: &Value) {
        let Some(msg_id) = msg.get("id").and_then(|v| v.as_str()) else {
            return;
        };
        let Some(atts) = msg.get("attachments").and_then(|v| v.as_array()) else {
            return;
        };
        for (idx, att) in atts.iter().enumerate() {
            if !is_cacheable_attachment(att) {
                continue;
            }
            let att_id = att
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| idx.to_string());
            let filename = att
                .get("filename")
                .and_then(|v| v.as_str())
                .unwrap_or("image.png");
            let url = att
                .get("url")
                .and_then(|v| v.as_str())
                .or_else(|| att.get("proxy_url").and_then(|v| v.as_str()))
                .map(str::to_string);
            let proxy_url = att
                .get("proxy_url")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let Some(primary_url) = url else {
                continue;
            };

            let key = media_cache_key(msg_id, &att_id, filename);
            let dest = std::path::Path::new(MEDIA_CACHE_DIR).join(&key);
            if dest.exists() {
                continue;
            }

            let http = self.http_client().clone();
            let http_fallback = self.http_direct.clone();
            let used_proxy = self.use_upstream_proxy();
            tokio::spawn(async move {
                let _ = std::fs::create_dir_all(MEDIA_CACHE_DIR);
                let mut bytes_opt = None;
                for candidate in [Some(primary_url), proxy_url].into_iter().flatten() {
                    let res = match http.get(&candidate).send().await {
                        Ok(r) => Ok(r),
                        Err(_) if used_proxy => http_fallback.get(&candidate).send().await,
                        Err(e) => Err(e),
                    };
                    if let Ok(resp) = res {
                        if resp.status().is_success() {
                            if let Ok(b) = resp.bytes().await {
                                if !b.is_empty() && (b.len() as u64) <= MAX_CACHED_MEDIA_BYTES {
                                    bytes_opt = Some(b);
                                    break;
                                }
                            }
                        }
                    }
                }
                if let Some(b) = bytes_opt {
                    let tmp = dest.with_extension("tmp");
                    if std::fs::write(&tmp, &b).is_ok() {
                        let _ = std::fs::rename(&tmp, &dest);
                        if MEDIA_SAVES.fetch_add(1, Ordering::Relaxed) % 25 == 0 {
                            prune_media_cache_dir();
                        }
                    }
                }
            });
        }
    }

    async fn cache_message(&self, msg: &Value) {
        if !self.cfg().plugins.message_logger {
            return;
        }
        self.spawn_cache_attachments(msg);
        if let Some((id, cached)) = Self::extract_cached_message(msg) {
            self.msg_cache.lock().await.insert(id, cached);
        }
    }

    async fn cache_messages_batch(&self, msgs: &[Value]) {
        if !self.cfg().plugins.message_logger || msgs.is_empty() {
            return;
        }
        let mut cached_media_msgs = 0usize;
        for msg in msgs {
            if cached_media_msgs < 15
                && msg
                    .get("attachments")
                    .and_then(|v| v.as_array())
                    .map(|a| !a.is_empty())
                    .unwrap_or(false)
            {
                self.spawn_cache_attachments(msg);
                cached_media_msgs += 1;
            }
        }
        let mut cache = self.msg_cache.lock().await;
        for msg in msgs {
            if let Some((id, cached)) = Self::extract_cached_message(msg) {
                cache.insert(id, cached);
            }
        }
    }

    /// Smart role contrast: keep normal colored roles, but turn unreadable dark/black role colors (< 55 luma) to default white (0)
    pub fn apply_white_nicknames_role(&self, role: &mut Value) {
        if !self.cfg().plugins.white_nicknames {
            return;
        }
        let is_too_dark = |c: u64| -> bool {
            if c == 0 {
                return false;
            }
            let r = (c >> 16) & 0xFF;
            let g = (c >> 8) & 0xFF;
            let b = c & 0xFF;
            let luma = (299 * r + 587 * g + 114 * b) / 1000;
            luma < 55
        };

        if let Some(obj) = role.as_object_mut() {
            if let Some(c) = obj.get("color").and_then(|v| v.as_u64()) {
                if is_too_dark(c) {
                    obj.insert("color".into(), Value::from(0));
                }
            }
            if let Some(colors) = obj.get_mut("colors").and_then(|v| v.as_object_mut()) {
                let p = colors.get("primary_color").and_then(|v| v.as_u64()).unwrap_or(0);
                if is_too_dark(p) {
                    colors.insert("primary_color".into(), Value::from(0));
                    colors.insert("secondary_color".into(), Value::Null);
                    colors.insert("tertiary_color".into(), Value::Null);
                }
            }
        }
    }

    pub fn apply_white_nicknames_guild(&self, guild: &mut Value) {
        if !self.cfg().plugins.white_nicknames {
            return;
        }
        if let Some(roles) = guild.get_mut("roles").and_then(|v| v.as_array_mut()) {
            for r in roles.iter_mut() {
                self.apply_white_nicknames_role(r);
            }
        }
    }

    /// ShowMeYourName: decorate user objects with "Display (@username)"
    pub fn apply_show_me_your_name_user(&self, user: &mut Value) {
        let cfg = self.cfg();
        if !cfg.plugins.show_me_your_name {
            return;
        }
        let Some(obj) = user.as_object_mut() else {
            return;
        };
        let Some(username) = obj
            .get("username")
            .and_then(|v| v.as_str())
            .map(str::to_string)
        else {
            return;
        };

        if let Some(global_name) = obj
            .get("global_name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
        {
            let tag = format!("(@{})", username);
            if !global_name.eq_ignore_ascii_case(&username) && !global_name.contains(&tag) {
                obj.insert(
                    "global_name".into(),
                    Value::String(format!("{} {}", global_name, tag)),
                );
            }
        }
    }

    pub fn apply_show_me_your_name_member_with_username(
        &self,
        member: &mut Value,
        fallback_username: Option<&str>,
    ) {
        let username = member
            .get("user")
            .and_then(|u| u.get("username"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| fallback_username.map(str::to_string));

        if let Some(user) = member.get_mut("user") {
            self.apply_show_me_your_name_user(user);
        }

        if !self.cfg().plugins.show_me_your_name {
            return;
        }

        if let (Some(uname), Some(nick)) = (
            username,
            member
                .get("nick")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        ) {
            let tag = format!("(@{})", uname);
            if !nick.eq_ignore_ascii_case(&uname) && !nick.contains(&tag) {
                member["nick"] = Value::String(format!("{} {}", nick, tag));
            }
        }
    }

    pub fn apply_show_me_your_name_member(&self, member: &mut Value) {
        self.apply_show_me_your_name_member_with_username(member, None);
    }

    pub fn apply_show_me_your_name_message(&self, msg: &mut Value) {
        if !self.cfg().plugins.show_me_your_name {
            return;
        }
        let author_username = msg
            .pointer("/author/username")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        if let Some(author) = msg.get_mut("author") {
            self.apply_show_me_your_name_user(author);
        }
        if let Some(member) = msg.get_mut("member") {
            self.apply_show_me_your_name_member_with_username(member, author_username.as_deref());
        }
        if let Some(ref_msg) = msg.get_mut("referenced_message") {
            let ref_uname = ref_msg
                .pointer("/author/username")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if let Some(author) = ref_msg.get_mut("author") {
                self.apply_show_me_your_name_user(author);
            }
            if let Some(member) = ref_msg.get_mut("member") {
                self.apply_show_me_your_name_member_with_username(member, ref_uname.as_deref());
            }
        }
    }

    fn parse_perm_bits(val: Option<&Value>) -> u64 {
        val.and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| v.as_u64())
        })
        .unwrap_or(0)
    }

    /// Exact per-user Discord permission check: unhide & tag [hidden] ONLY channels hidden from `my_uid`
    pub async fn apply_show_hidden_guild(
        &self,
        guild: &mut Value,
        my_uid: Option<&str>,
        merged_roles: Option<&[String]>,
    ) {
        if !self.cfg().plugins.show_hidden_channels {
            return;
        }
        let Some(uid) = my_uid else {
            return;
        };
        let guild_id = guild
            .get("id")
            .or_else(|| guild.pointer("/properties/id"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let Some(gid) = guild_id else {
            return;
        };

        let owner_id = guild
            .get("owner_id")
            .or_else(|| guild.pointer("/properties/owner_id"))
            .and_then(|v| v.as_str());
        if owner_id == Some(uid) {
            return; // Server owner sees all channels
        }

        // Collect role permissions map
        let mut role_perms: HashMap<String, u64> = HashMap::new();
        if let Some(roles) = guild.get("roles").and_then(|v| v.as_array()) {
            for r in roles {
                if let Some(rid) = r.get("id").and_then(|v| v.as_str()) {
                    role_perms.insert(rid.to_string(), Self::parse_perm_bits(r.get("permissions")));
                }
            }
        }

        // Find current user's roles in this guild (from READY merged_members + GUILD_CREATE members)
        let mut my_roles: HashSet<String> = HashSet::new();
        my_roles.insert(gid.clone()); // @everyone
        if let Some(extra) = merged_roles {
            for rid in extra {
                my_roles.insert(rid.clone());
            }
        }
        if let Some(members) = guild.get("members").and_then(|v| v.as_array()) {
            for m in members {
                let m_uid = m
                    .pointer("/user/id")
                    .or_else(|| m.get("user_id"))
                    .and_then(|v| v.as_str());
                if m_uid == Some(uid) {
                    if let Some(r_arr) = m.get("roles").and_then(|v| v.as_array()) {
                        for r in r_arr {
                            if let Some(rid) = r.as_str() {
                                my_roles.insert(rid.to_string());
                            }
                        }
                    }
                    break;
                }
            }
        }

        let mut base_perms: u64 = 0;
        for rid in &my_roles {
            if let Some(&p) = role_perms.get(rid) {
                base_perms |= p;
            }
        }
        if (base_perms & ADMINISTRATOR_BIT) != 0 {
            return; // Administrator sees all channels
        }

        let mut discovered_hidden: Vec<String> = Vec::new();
        let mut unhide_channel = |ch: &mut Value| {
            let mut perms = base_perms;
            let mut ow_type_is_str = false;
            if let Some(overwrites) = ch.get("permission_overwrites").and_then(|v| v.as_array()) {
                if let Some(first) = overwrites.first() {
                    if first.get("type").and_then(|v| v.as_str()).is_some() {
                        ow_type_is_str = true;
                    }
                }
                // 1. @everyone overwrite
                for ow in overwrites {
                    if ow.get("id").and_then(|v| v.as_str()) == Some(gid.as_str()) {
                        perms &= !Self::parse_perm_bits(ow.get("deny"));
                        perms |= Self::parse_perm_bits(ow.get("allow"));
                    }
                }
                // 2. Role overwrites (combined)
                let mut role_allow: u64 = 0;
                let mut role_deny: u64 = 0;
                for ow in overwrites {
                    let ow_id = ow.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let is_role = ow.get("type").and_then(|v| v.as_u64()) == Some(0)
                        || ow.get("type").and_then(|v| v.as_str()) == Some("role");
                    if is_role && ow_id != gid && my_roles.contains(ow_id) {
                        role_allow |= Self::parse_perm_bits(ow.get("allow"));
                        role_deny |= Self::parse_perm_bits(ow.get("deny"));
                    }
                }
                perms &= !role_deny;
                perms |= role_allow;
                // 3. Member overwrite
                for ow in overwrites {
                    let ow_id = ow.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let is_member = ow.get("type").and_then(|v| v.as_u64()) == Some(1)
                        || ow.get("type").and_then(|v| v.as_str()) == Some("member");
                    if is_member && ow_id == uid {
                        perms &= !Self::parse_perm_bits(ow.get("deny"));
                        perms |= Self::parse_perm_bits(ow.get("allow"));
                    }
                }
            }

            if (perms & VIEW_CHANNEL_BIT) != 0 {
                return; // Already visible to this user — do NOT touch or mark [hidden]
            }

            let member_type = if ow_type_is_str {
                Value::String("member".into())
            } else {
                Value::from(1)
            };

            if let Some(cid) = ch.get("id").and_then(|v| v.as_str()) {
                discovered_hidden.push(cid.to_string());
            }

            // Channel IS hidden from this user:
            // Keep @everyone VIEW_CHANNEL deny (so Phoenix renders the lock icon) + grant member VIEW_CHANNEL
            // while denying CONNECT on voice/stage (non-clickable) and SEND_MESSAGES|READ_HISTORY on text (locked chat).
            let ch_type = ch.get("type").and_then(|v| v.as_u64()).unwrap_or(0);
            let is_vocal = ch_type == 2 || ch_type == 13;
            let is_category = ch_type == 4;
            let role_type = if ow_type_is_str {
                Value::String("role".into())
            } else {
                Value::from(0)
            };
            let new_overwrites = if is_category {
                if (base_perms & VIEW_CHANNEL_BIT) != 0 {
                    Value::Array(Vec::new())
                } else {
                    json!([{
                        "id": uid,
                        "type": member_type,
                        "allow": VIEW_CHANNEL_BIT.to_string(),
                        "deny": "0"
                    }])
                }
            } else {
                let deny_bits = if is_vocal {
                    CONNECT_BIT
                } else {
                    SEND_MESSAGES_BIT | READ_HISTORY_BIT
                };
                json!([
                    {
                        "id": gid,
                        "type": role_type,
                        "allow": "0",
                        "deny": VIEW_CHANNEL_BIT.to_string()
                    },
                    {
                        "id": uid,
                        "type": member_type,
                        "allow": VIEW_CHANNEL_BIT.to_string(),
                        "deny": deny_bits.to_string()
                    }
                ])
            };
            if let Some(obj) = ch.as_object_mut() {
                obj.insert("permission_overwrites".into(), new_overwrites);
                // Clear channel obfuscation / opt-in hidden flags if set
                if obj.contains_key("flags") {
                    obj.insert("flags".into(), Value::from(0));
                }
            }

            let cur_name = ch
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if cur_name.is_empty() || cur_name == "___hidden___" {
                ch["name"] = Value::String("нет-доступа".into());
            }
        };

        if let Some(channels) = guild.get_mut("channels").and_then(|v| v.as_array_mut()) {
            for ch in channels.iter_mut() {
                unhide_channel(ch);
            }
        }
        if let Some(writes) = guild
            .pointer_mut("/channel_updates/writes")
            .and_then(|v| v.as_array_mut())
        {
            for ch in writes.iter_mut() {
                unhide_channel(ch);
            }
        }
        if !discovered_hidden.is_empty() {
            self.hidden_channels.lock().await.extend(discovered_hidden);
        }
    }

    /// FakeNitro: unlock client-side Nitro UI (emoji/sticker pickers, etc.)
    pub fn spoof_user_premium(&self, user: &mut Value) {
        if !self.cfg().plugins.fake_nitro || !self.cfg().fake_nitro.spoof_premium_client {
            return;
        }
        if let Some(obj) = user.as_object_mut() {
            obj.insert("premium_type".into(), Value::from(2));
            obj.insert("premium".into(), Value::Bool(true));
        }
    }

    async fn index_guild_assets(&self, guild: &Value) {
        let Some(guild_id) = guild.get("id").and_then(|v| v.as_str()).map(str::to_string) else {
            return;
        };
        let mut cache = self.nitro_cache.lock().await;

        if let Some(channels) = guild.get("channels").and_then(|v| v.as_array()) {
            for ch in channels {
                if let Some(ch_id) = ch.get("id").and_then(|v| v.as_str()) {
                    cache
                        .channel_to_guild
                        .insert(ch_id.to_string(), guild_id.clone());
                }
            }
        }

        if let Some(emojis) = guild.get("emojis").and_then(|v| v.as_array()) {
            let set = cache.guild_emojis.entry(guild_id.clone()).or_default();
            for e in emojis {
                if let Some(eid) = e.get("id").and_then(|v| v.as_str()) {
                    set.insert(eid.to_string());
                }
            }
        }

        if let Some(stickers) = guild.get("stickers").and_then(|v| v.as_array()) {
            let mut sticker_ids = Vec::with_capacity(stickers.len());
            for s in stickers {
                if let Some(sid) = s.get("id").and_then(|v| v.as_str()) {
                    sticker_ids.push(sid.to_string());
                    if let Some(fmt) = s.get("format_type").and_then(|v| v.as_u64()) {
                        cache.sticker_formats.insert(sid.to_string(), fmt);
                    }
                }
            }
            let set = cache.guild_stickers.entry(guild_id).or_default();
            set.extend(sticker_ids);
        }
    }

    /// FakeNitro: rewrite external/animated emojis & stickers in outgoing POST/PATCH messages
    pub async fn apply_fake_nitro_outgoing(&self, path: &str, body: &mut Value) {
        if !self.cfg().plugins.fake_nitro {
            return;
        }
        let Some(obj) = body.as_object_mut() else {
            return;
        };

        let channel_id = path
            .split("/channels/")
            .nth(1)
            .and_then(|s| s.split('/').next())
            .unwrap_or("");

        let cache = self.nitro_cache.lock().await;
        let guild_id = cache.channel_to_guild.get(channel_id);
        let local_emojis = guild_id.and_then(|gid| cache.guild_emojis.get(gid));
        let local_stickers = guild_id.and_then(|gid| cache.guild_stickers.get(gid));

        if self.cfg().fake_nitro.enable_emoji_bypass {
            if let Some(content) = obj.get("content").and_then(|v| v.as_str()).map(str::to_string) {
                let rewritten = rewrite_fake_nitro_emojis(
                    &content,
                    self.cfg().fake_nitro.emoji_size,
                    local_emojis,
                );
                if rewritten != content {
                    info!("FakeNitro: rewrote custom emoji(s) in channel {}", channel_id);
                    obj.insert("content".into(), Value::String(rewritten));
                }
            }
        }

        if self.cfg().fake_nitro.enable_sticker_bypass {
            let sticker_ids: Vec<String> = obj
                .get("sticker_ids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();

            if !sticker_ids.is_empty() {
                let all_local = local_stickers
                    .map(|set| sticker_ids.iter().all(|id| set.contains(id)))
                    .unwrap_or(false);

                if !all_local {
                    obj.remove("sticker_ids");
                    let mut links = Vec::with_capacity(sticker_ids.len());
                    for sid in &sticker_ids {
                        let fmt = cache.sticker_formats.get(sid).copied().unwrap_or(1);
                        let ext = if fmt == 4 { "gif" } else { "png" };
                        links.push(format!(
                            "https://media.discordapp.net/stickers/{}.{}?size={}",
                            sid, ext, self.cfg().fake_nitro.sticker_size
                        ));
                    }
                    let existing = obj
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    let new_content = if existing.is_empty() {
                        links.join(" ")
                    } else {
                        format!("{} {}", existing, links.join(" "))
                    };
                    info!("FakeNitro: rewrote sticker(s) {:?} in channel {}", sticker_ids, channel_id);
                    obj.insert("content".into(), Value::String(new_content));
                }
            }
        }
    }

    /// Process REST JSON responses from Discord before returning to Phoenix.
    /// Returns true if `json` was modified and needs re-serialization.
    pub async fn process_rest_response(&self, path: &str, json: &mut Value) -> bool {
        let cfg = self.cfg();
        if path.ends_with("/users/@me") {
            if let Some(uid) = json.get("id").and_then(|v| v.as_str()).map(str::to_string) {
                *self.my_user_id.lock().await = Some(uid);
            }
            if cfg.plugins.fake_nitro && cfg.fake_nitro.spoof_premium_client {
                self.spoof_user_premium(json);
                return true;
            }
            return false;
        } else if path.contains("/profile") {
            let mut modified = false;
            if cfg.plugins.show_me_your_name || cfg.plugins.white_nicknames {
                if let Some(user) = json.get_mut("user") {
                    self.apply_show_me_your_name_user(user);
                    modified = true;
                }
                if let Some(member) = json.get_mut("guild_member") {
                    self.apply_show_me_your_name_member(member);
                    modified = true;
                }
            }
            return modified;
        } else if path.contains("/messages") {
            let mut modified = false;
            if let Some(arr) = json.as_array_mut() {
                self.cache_messages_batch(arr).await;
                if cfg.plugins.show_me_your_name {
                    for msg in arr.iter_mut() {
                        self.apply_show_me_your_name_message(msg);
                    }
                    modified = true;
                }
                if cfg.plugins.message_logger && cfg.message_logger.keep_deleted_in_chat {
                    if let Some(ch_id) = path
                        .split("/channels/")
                        .nth(1)
                        .and_then(|s| s.split('/').next())
                    {
                        let deleted = self.msg_cache.lock().await.get_deleted_for_channel(ch_id);
                        if !deleted.is_empty() {
                            let existing_ids: HashSet<String> = arr
                                .iter()
                                .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
                                .collect();
                            let min_id: u64 = arr
                                .iter()
                                .filter_map(|m| m.get("id").and_then(|v| v.as_str()).and_then(|s| s.parse::<u64>().ok()))
                                .min()
                                .unwrap_or(0);
                            let mut spliced = false;
                            for mut dm in deleted {
                                let did = dm.get("id").and_then(|v| v.as_str()).unwrap_or("");
                                let did_num = did.parse::<u64>().unwrap_or(0);
                                if !did.is_empty() && !existing_ids.contains(did) && did_num >= min_id {
                                    self.apply_show_me_your_name_message(&mut dm);
                                    arr.push(dm);
                                    spliced = true;
                                }
                            }
                            if spliced {
                                arr.sort_by(|a, b| {
                                    let ia = a.get("id").and_then(|v| v.as_str()).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    let ib = b.get("id").and_then(|v| v.as_str()).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    ib.cmp(&ia)
                                });
                                modified = true;
                            }
                        }
                    }
                }
            } else if json.is_object() {
                self.cache_message(json).await;
                if cfg.plugins.show_me_your_name {
                    self.apply_show_me_your_name_message(json);
                    modified = true;
                }
            }
            return modified;
        }
        false
    }

    /// Append deleted/edited message event to local JSONL log
    fn append_log(&self, event: &str, record: Value) {
        let line = json!({
            "ts": Utc::now().to_rfc3339(),
            "event": event,
            "data": record,
        });
        match OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.cfg().message_logger.log_file)
        {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", line);
            }
            Err(e) => warn!("MessageLogger failed to write log: {}", e),
        }
    }

    /// Process Gateway dispatch events (server -> client). Returns Some(json) to forward, or None to drop.
    pub async fn process_gateway_event(&self, mut payload: Value) -> Option<Value> {
        let op = payload.get("op").and_then(|v| v.as_u64()).unwrap_or(99);
        if op != 0 {
            return Some(payload);
        }
        let event_type = payload
            .get("t")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        match event_type.as_str() {
            "READY" => {
                if let Some(d) = payload.get_mut("d") {
                    let my_uid = d
                        .pointer("/user/id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    if let Some(ref uid) = my_uid {
                        *self.my_user_id.lock().await = Some(uid.clone());
                    }
                    if let Some(user) = d.get_mut("user") {
                        self.spoof_user_premium(user);
                    }
                    // Extract current user's roles per guild from READY's top-level `merged_members`
                    let merged_roles_per_guild: Vec<Vec<String>> = d
                        .get("merged_members")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .map(|guild_members| {
                                    let mut roles = Vec::new();
                                    if let Some(mlist) = guild_members.as_array() {
                                        for m in mlist {
                                            let m_uid = m
                                                .get("user_id")
                                                .or_else(|| m.pointer("/user/id"))
                                                .and_then(|v| v.as_str());
                                            if m_uid == my_uid.as_deref() || mlist.len() == 1 {
                                                if let Some(r_arr) =
                                                    m.get("roles").and_then(|v| v.as_array())
                                                {
                                                    for r in r_arr {
                                                        if let Some(rid) = r.as_str() {
                                                            roles.push(rid.to_string());
                                                        }
                                                    }
                                                }
                                                break;
                                            }
                                        }
                                    }
                                    roles
                                })
                                .collect()
                        })
                        .unwrap_or_default();

                    // Index friends, guilds, and group DMs for RelationshipNotifier
                    {
                        let mut rc = self.rel_cache.lock().await;
                        if let Some(users) = d.get("users").and_then(|v| v.as_array()) {
                            let mut user_map: HashMap<String, String> = HashMap::new();
                            for u in users {
                                if let Some(uid) = u.get("id").and_then(|v| v.as_str()) {
                                    let uname = u.get("username").and_then(|v| v.as_str()).unwrap_or("unknown");
                                    let gn = u.get("global_name").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                                    let label = match gn {
                                        Some(g) => format!("{} (@{})", g, uname),
                                        None => format!("@{}", uname),
                                    };
                                    user_map.insert(uid.to_string(), label);
                                }
                            }
                            if let Some(rels) = d.get("relationships").and_then(|v| v.as_array()) {
                                for r in rels {
                                    if r.get("type").and_then(|v| v.as_u64()) == Some(1) {
                                        if let Some(uid) = r.get("id").and_then(|v| v.as_str()) {
                                            let label = user_map
                                                .get(uid)
                                                .cloned()
                                                .unwrap_or_else(|| uid.to_string());
                                            rc.friends.insert(uid.to_string(), label);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(pchs) = d.get("private_channels").and_then(|v| v.as_array()) {
                            for ch in pchs {
                                if ch.get("type").and_then(|v| v.as_u64()) == Some(3) {
                                    if let Some(cid) = ch.get("id").and_then(|v| v.as_str()) {
                                        let name = ch
                                            .get("name")
                                            .and_then(|v| v.as_str())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or("Группа")
                                            .to_string();
                                        rc.group_dms.insert(cid.to_string(), name);
                                    }
                                }
                            }
                        }
                    }

                    if let Some(users) = d.get_mut("users").and_then(|v| v.as_array_mut()) {
                        for u in users.iter_mut() {
                            self.apply_show_me_your_name_user(u);
                        }
                    }

                    if let Some(guilds) = d.get_mut("guilds").and_then(|v| v.as_array_mut()) {
                        for (idx, g) in guilds.iter_mut().enumerate() {
                            if let Some(gid) = g
                                .get("id")
                                .or_else(|| g.pointer("/properties/id"))
                                .and_then(|v| v.as_str())
                            {
                                let gname = g
                                    .pointer("/properties/name")
                                    .or_else(|| g.get("name"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(gid)
                                    .to_string();
                                self.rel_cache
                                    .lock()
                                    .await
                                    .guilds
                                    .insert(gid.to_string(), gname);
                            }
                            self.index_guild_assets(g).await;
                            let m_roles = merged_roles_per_guild.get(idx).map(|v| v.as_slice());
                            self.apply_show_hidden_guild(g, my_uid.as_deref(), m_roles).await;
                            self.apply_white_nicknames_guild(g);
                            if let Some(members) =
                                g.get_mut("members").and_then(|v| v.as_array_mut())
                            {
                                for m in members.iter_mut() {
                                    self.apply_show_me_your_name_member(m);
                                }
                            }
                        }
                    }
                }
            }
            "USER_UPDATE" => {
                if let Some(d) = payload.get_mut("d") {
                    self.spoof_user_premium(d);
                    self.apply_show_me_your_name_user(d);
                }
            }
            "MESSAGE_CREATE" => {
                if let Some(d) = payload.get_mut("d") {
                    self.cache_message(d).await;
                    self.apply_show_me_your_name_message(d);
                }
            }
            "MESSAGE_UPDATE" => {
                if let Some(d) = payload.get_mut("d") {
                    if self.cfg().plugins.message_logger {
                        let id = d.get("id").and_then(|v| v.as_str()).map(str::to_string);
                        let new_content = d
                            .get("content")
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        if let (Some(id), Some(new_c)) = (id, new_content) {
                            let mut cache = self.msg_cache.lock().await;
                            if let Some(mut old) = cache.get(&id).cloned() {
                                if old.content != new_c {
                                    let now_time = chrono::Local::now().format("%H:%M:%S").to_string();
                                    self.append_log(
                                        "MESSAGE_UPDATE",
                                        json!({
                                            "id": id,
                                            "channel_id": old.channel_id,
                                            "author_id": old.author_id,
                                            "author": old.author,
                                            "before": old.content,
                                            "after": new_c,
                                        }),
                                    );
                                    old.edit_history.push((now_time, old.content.clone()));
                                    if self.cfg().message_logger.show_edit_history {
                                        let mut embeds = d
                                            .get("embeds")
                                            .and_then(|v| v.as_array())
                                            .cloned()
                                            .unwrap_or_default();
                                        for (idx, (ts, prev_text)) in old.edit_history.iter().enumerate() {
                                            embeds.push(json!({
                                                "type": "rich",
                                                "color": 0xF0B232u32,
                                                "author": { "name": format!("Изменил #{} • {}", idx + 1, old.author) },
                                                "description": prev_text,
                                                "footer": { "text": format!("Было до правки • {}", ts) }
                                            }));
                                        }
                                        d["embeds"] = Value::Array(embeds);
                                    }
                                    old.content = new_c;
                                    if let Some(obj) = old.raw.as_object_mut() {
                                        obj.insert("content".into(), Value::String(old.content.clone()));
                                    }
                                    cache.insert(id, old);
                                }
                            }
                        }
                    }
                    self.apply_show_me_your_name_message(d);
                }
            }
            "MESSAGE_DELETE" => {
                if self.cfg().plugins.message_logger {
                    let id = payload
                        .pointer("/d/id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let ch_id = payload
                        .pointer("/d/channel_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let cached = self.msg_cache.lock().await.get(&id).cloned();

                    self.append_log(
                        "MESSAGE_DELETE",
                        json!({
                            "id": id,
                            "channel_id": ch_id,
                            "author_id": cached.as_ref().map(|c| c.author_id.as_str()).unwrap_or(""),
                            "author": cached.as_ref().map(|c| c.author.as_str()).unwrap_or("unknown"),
                            "content": cached.as_ref().map(|c| c.content.as_str()).unwrap_or("<not cached>"),
                            "attachments": cached.as_ref().map(|c| &c.attachments),
                        }),
                    );
                    info!("MessageLogger: logged deleted msg {} in channel {}", id, ch_id);

                    if self.cfg().message_logger.keep_deleted_in_chat {
                        if let Some(orig) = cached {
                            // Delay 300ms so Phoenix's optimistic HTTP DELETE 204 callback finishes first
                            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                            let now_time = chrono::Local::now().format("%H:%M:%S").to_string();
                            let mut full = orig.raw;
                            let orig_embeds = full
                                .get("embeds")
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let mut embeds = Vec::with_capacity(orig.edit_history.len() + 1 + orig_embeds.len());
                            for (idx, (ts, prev_text)) in orig.edit_history.iter().enumerate() {
                                embeds.push(json!({
                                    "type": "rich",
                                    "color": 0xF0B232u32,
                                    "author": { "name": format!("Изменил #{} • {}", idx + 1, orig.author) },
                                    "description": prev_text,
                                    "footer": { "text": format!("Было до правки • {}", ts) }
                                }));
                            }
                            let mut desc = if orig.content.is_empty() {
                                String::new()
                            } else {
                                orig.content.clone()
                            };

                            // Rewrite cached attachments to local HTTPS (inline in Phoenix) + local HTTP (browser click)
                            let mut rendered_links: Vec<String> = Vec::new();
                            let mut embed_image_obj: Option<Value> = None;
                            if let Some(atts) = full.get_mut("attachments").and_then(|v| v.as_array_mut()) {
                                for (idx, att) in atts.iter_mut().enumerate() {
                                    let att_id = att
                                        .get("id")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string)
                                        .unwrap_or_else(|| idx.to_string());
                                    let fname = att
                                        .get("filename")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("file")
                                        .to_string();
                                    let key = media_cache_key(&id, &att_id, &fname);
                                    let local_path = std::path::Path::new(MEDIA_CACHE_DIR).join(&key);
                                    if !local_path.exists() && is_cacheable_attachment(att) {
                                        for _ in 0..12 {
                                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                                            if local_path.exists() {
                                                break;
                                            }
                                        }
                                    }
                                    if local_path.exists() {
                                        let inline_url = format!("https://discord.com/__pm_media/{}", key);
                                        let open_url = format!("http://127.0.0.1:{}/media/{}", crate::webui::UI_PORT, key);
                                        att["url"] = Value::String(inline_url.clone());
                                        att["proxy_url"] = Value::String(inline_url.clone());
                                        if embed_image_obj.is_none() && is_image_attachment(att) {
                                            let mut img = json!({
                                                "url": inline_url,
                                                "proxy_url": inline_url,
                                            });
                                            if let Some(w) = att.get("width").and_then(|v| v.as_u64()) {
                                                img["width"] = Value::from(w);
                                            }
                                            if let Some(h) = att.get("height").and_then(|v| v.as_u64()) {
                                                img["height"] = Value::from(h);
                                            }
                                            embed_image_obj = Some(img);
                                        }
                                        rendered_links.push(format!("[🖼 {}]({})", fname, open_url));
                                    } else if let Some(u) = att.get("url").and_then(|v| v.as_str()) {
                                        rendered_links.push(format!("[{}]({})", fname, u));
                                    }
                                }
                            }
                            if !rendered_links.is_empty() {
                                if !desc.is_empty() {
                                    desc.push_str("\n\n");
                                }
                                desc.push_str("Вложения: ");
                                desc.push_str(&rendered_links.join(", "));
                            } else if !orig.attachments.is_empty() {
                                if !desc.is_empty() {
                                    desc.push_str("\n\n");
                                }
                                desc.push_str("Вложения: ");
                                desc.push_str(&orig.attachments.join(", "));
                            }
                            if desc.is_empty() {
                                desc = "*[пустое сообщение]*".to_string();
                            }
                            let mut del_embed = json!({
                                "type": "rich",
                                "color": 0xED4245u32,
                                "author": { "name": format!("Удалено • автор: {}", orig.author) },
                                "description": desc,
                                "footer": { "text": format!("Удалено в {} • ID {}", now_time, id) }
                            });
                            if let Some(img) = embed_image_obj {
                                del_embed["image"] = img;
                            }
                            embeds.push(del_embed);
                            embeds.extend(orig_embeds);
                            full["content"] = Value::String(String::new());
                            full["embeds"] = Value::Array(embeds);
                            full["edited_timestamp"] = Value::String(Utc::now().to_rfc3339());
                            self.msg_cache
                                .lock()
                                .await
                                .record_deleted(ch_id.clone(), full.clone());
                            payload["t"] = Value::String("MESSAGE_CREATE".into());
                            payload["d"] = full;
                            return Some(payload);
                        }
                        return None;
                    }
                }
            }
            "MESSAGE_DELETE_BULK" => {
                if self.cfg().plugins.message_logger {
                    let ch_id = payload
                        .pointer("/d/channel_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if let Some(ids) = payload.pointer("/d/ids").and_then(|v| v.as_array()) {
                        let cache = self.msg_cache.lock().await;
                        for id_val in ids {
                            if let Some(id) = id_val.as_str() {
                                let cached = cache.get(id);
                                self.append_log(
                                    "MESSAGE_DELETE_BULK",
                                    json!({
                                        "id": id,
                                        "channel_id": ch_id,
                                        "author": cached.map(|c| c.author.as_str()).unwrap_or("unknown"),
                                        "content": cached.map(|c| c.content.as_str()).unwrap_or("<not cached>"),
                                    }),
                                );
                            }
                        }
                    }
                    if self.cfg().message_logger.keep_deleted_in_chat {
                        return None;
                    }
                }
            }
            "GUILD_CREATE" => {
                if let Some(d) = payload.get_mut("d") {
                    let my_uid = self.my_user_id.lock().await.clone();
                    self.index_guild_assets(d).await;
                    self.apply_show_hidden_guild(d, my_uid.as_deref(), None).await;
                    self.apply_white_nicknames_guild(d);
                    if let Some(members) = d.get_mut("members").and_then(|v| v.as_array_mut()) {
                        for m in members.iter_mut() {
                            self.apply_show_me_your_name_member(m);
                        }
                    }
                }
            }
            "GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE" => {
                if let Some(role) = payload.pointer_mut("/d/role") {
                    self.apply_white_nicknames_role(role);
                }
            }
            "GUILD_MEMBER_LIST_UPDATE" => {
                if let Some(ops) = payload.pointer_mut("/d/ops").and_then(|v| v.as_array_mut()) {
                    for op in ops.iter_mut() {
                        if let Some(items) = op.get_mut("items").and_then(|v| v.as_array_mut()) {
                            for item in items.iter_mut() {
                                if let Some(member) = item.get_mut("member") {
                                    self.apply_show_me_your_name_member(member);
                                }
                            }
                        }
                        if let Some(member) = op.pointer_mut("/item/member") {
                            self.apply_show_me_your_name_member(member);
                        }
                    }
                }
            }
            "GUILD_MEMBERS_CHUNK" => {
                if let Some(members) = payload.pointer_mut("/d/members").and_then(|v| v.as_array_mut()) {
                    for m in members.iter_mut() {
                        self.apply_show_me_your_name_member(m);
                    }
                }
            }
            "GUILD_EMOJIS_UPDATE" => {
                if let Some(d) = payload.get("d") {
                    if let (Some(gid), Some(emojis)) = (
                        d.get("guild_id").and_then(|v| v.as_str()),
                        d.get("emojis").and_then(|v| v.as_array()),
                    ) {
                        let mut cache = self.nitro_cache.lock().await;
                        let set = cache.guild_emojis.entry(gid.to_string()).or_default();
                        set.clear();
                        for e in emojis {
                            if let Some(eid) = e.get("id").and_then(|v| v.as_str()) {
                                set.insert(eid.to_string());
                            }
                        }
                    }
                }
            }
            "GUILD_STICKERS_UPDATE" => {
                if let Some(d) = payload.get("d") {
                    if let (Some(gid), Some(stickers)) = (
                        d.get("guild_id").and_then(|v| v.as_str()),
                        d.get("stickers").and_then(|v| v.as_array()),
                    ) {
                        let mut cache = self.nitro_cache.lock().await;
                        let mut new_set = HashSet::new();
                        for s in stickers {
                            if let Some(sid) = s.get("id").and_then(|v| v.as_str()) {
                                new_set.insert(sid.to_string());
                                if let Some(fmt) = s.get("format_type").and_then(|v| v.as_u64()) {
                                    cache.sticker_formats.insert(sid.to_string(), fmt);
                                }
                            }
                        }
                        cache.guild_stickers.insert(gid.to_string(), new_set);
                    }
                }
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => {
                if let Some(d) = payload.get_mut("d") {
                    if let (Some(ch_id), Some(gid)) = (
                        d.get("id").and_then(|v| v.as_str()),
                        d.get("guild_id").and_then(|v| v.as_str()),
                    ) {
                        self.nitro_cache
                            .lock()
                            .await
                            .channel_to_guild
                            .insert(ch_id.to_string(), gid.to_string());
                    }
                }
            }
            "GUILD_DELETE" => {
                if self.cfg().plugins.relationship_notifier {
                    if let Some(d) = payload.get("d") {
                        let unavailable = d.get("unavailable").and_then(|v| v.as_bool()).unwrap_or(false);
                        if !unavailable {
                            if let Some(gid) = d.get("id").and_then(|v| v.as_str()) {
                                let name = self
                                    .rel_cache
                                    .lock()
                                    .await
                                    .guilds
                                    .remove(gid)
                                    .unwrap_or_else(|| gid.to_string());
                                self.append_relationship_log(
                                    "GUILD_DELETE",
                                    &format!("Удалён/кикнут с сервера: {}", name),
                                    gid,
                                );
                            }
                        }
                    }
                }
            }
            "RELATIONSHIP_ADD" => {
                if let Some(d) = payload.get("d") {
                    if d.get("type").and_then(|v| v.as_u64()) == Some(1) {
                        if let Some(uid) = d.get("id").and_then(|v| v.as_str()) {
                            let uname = d.pointer("/user/username").and_then(|v| v.as_str()).unwrap_or(uid);
                            let gn = d.pointer("/user/global_name").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                            let label = match gn {
                                Some(g) => format!("{} (@{})", g, uname),
                                None => format!("@{}", uname),
                            };
                            self.rel_cache.lock().await.friends.insert(uid.to_string(), label);
                        }
                    }
                }
            }
            "RELATIONSHIP_REMOVE" => {
                if self.cfg().plugins.relationship_notifier {
                    if let Some(d) = payload.get("d") {
                        if d.get("type").and_then(|v| v.as_u64()) == Some(1) {
                            if let Some(uid) = d.get("id").and_then(|v| v.as_str()) {
                                let label = self
                                    .rel_cache
                                    .lock()
                                    .await
                                    .friends
                                    .remove(uid)
                                    .unwrap_or_else(|| uid.to_string());
                                self.append_relationship_log(
                                    "RELATIONSHIP_REMOVE",
                                    &format!("Удалил из друзей: {}", label),
                                    uid,
                                );
                            }
                        }
                    }
                }
            }
            "CHANNEL_DELETE" => {
                if self.cfg().plugins.relationship_notifier {
                    if let Some(d) = payload.get("d") {
                        if d.get("type").and_then(|v| v.as_u64()) == Some(3) {
                            if let Some(cid) = d.get("id").and_then(|v| v.as_str()) {
                                let name = self
                                    .rel_cache
                                    .lock()
                                    .await
                                    .group_dms
                                    .remove(cid)
                                    .or_else(|| d.get("name").and_then(|v| v.as_str()).map(str::to_string))
                                    .unwrap_or_else(|| "Группа".to_string());
                                self.append_relationship_log(
                                    "CHANNEL_DELETE",
                                    &format!("Удалён из группы: {}", name),
                                    cid,
                                );
                            }
                        }
                    }
                }
            }
            "GUILD_MEMBER_ADD" | "GUILD_MEMBER_UPDATE" => {
                if let Some(d) = payload.get_mut("d") {
                    self.apply_show_me_your_name_member(d);
                }
            }
            _ => {}
        }

        Some(payload)
    }
}

fn rewrite_fake_nitro_emojis(
    input: &str,
    emoji_size: u32,
    local_emojis: Option<&HashSet<String>>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after_lt = &rest[start..];

        if let Some(end) = after_lt.find('>') {
            let token = &after_lt[1..end];
            if let Some((animated, id)) = parse_emoji_token(token) {
                let is_local_static = !animated
                    && local_emojis
                        .map(|set| set.contains(id))
                        .unwrap_or(false);
                if !is_local_static {
                    let ext = if animated { "gif" } else { "webp" };
                    out.push_str(&format!(
                        "https://cdn.discordapp.com/emojis/{}.{}?size={}&quality=lossless",
                        id, ext, emoji_size
                    ));
                    rest = &after_lt[end + 1..];
                    continue;
                }
            }
        }

        out.push('<');
        rest = &after_lt[1..];
    }

    out.push_str(rest);
    out
}

fn parse_emoji_token(token: &str) -> Option<(bool, &str)> {
    let mut parts = token.split(':');
    let prefix = parts.next()?;
    let name = parts.next()?;
    let id = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let animated = match prefix {
        "a" => true,
        "" => false,
        _ => return None,
    };

    if name.is_empty() || id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    Some((animated, id))
}

fn is_tracking_param(key: &str, host: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.starts_with("utm_")
        || matches!(
            k.as_str(),
            "si" | "igsh"
                | "igshid"
                | "fbclid"
                | "gclid"
                | "yclid"
                | "mc_cid"
                | "mc_eid"
                | "ref_src"
                | "ref_url"
                | "feature"
                | "pp"
                | "_r"
                | "_t"
                | "is_from_webapp"
                | "sender_device"
        )
        || ((host.contains("twitter.com") || host.contains("x.com") || host.contains("fxtwitter.com"))
            && matches!(k.as_str(), "s" | "t"))
}

fn transform_single_url(raw: &str, clear_urls: bool, fix_embeds: bool) -> String {
    let Ok(mut parsed) = Url::parse(raw) else {
        return raw.to_string();
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().to_string();

    if fix_embeds {
        let new_host = if matches!(host.as_str(), "x.com" | "www.x.com" | "twitter.com" | "www.twitter.com" | "mobile.twitter.com")
            && path.contains("/status/")
        {
            Some("fxtwitter.com")
        } else if matches!(host.as_str(), "tiktok.com" | "www.tiktok.com" | "vm.tiktok.com" | "vt.tiktok.com") {
            Some("vxtiktok.com")
        } else if matches!(host.as_str(), "instagram.com" | "www.instagram.com")
            && (path.starts_with("/p/") || path.starts_with("/reel/") || path.starts_with("/reels/"))
        {
            Some("ddinstagram.com")
        } else if matches!(host.as_str(), "reddit.com" | "www.reddit.com" | "old.reddit.com")
            && path.contains("/comments/")
        {
            Some("rxddit.com")
        } else {
            None
        };
        if let Some(h) = new_host {
            let _ = parsed.set_host(Some(h));
        }
    }

    if clear_urls && parsed.query().is_some() {
        let cur_host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        let kept: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(k, _)| !is_tracking_param(k, &cur_host))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        if kept.is_empty() {
            parsed.set_query(None);
        } else {
            let mut pairs = parsed.query_pairs_mut();
            pairs.clear();
            for (k, v) in kept {
                pairs.append_pair(&k, &v);
            }
        }
    }

    parsed.to_string()
}

fn transform_urls_in_text(input: &str, clear_urls: bool, fix_embeds: bool) -> String {
    if !input.contains("http://") && !input.contains("https://") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("http://").into_iter().chain(rest.find("https://")).min() {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '>' | ')' | ']' | '"' | '\''))
            .unwrap_or(after.len());
        let url_slice = &after[..end];
        out.push_str(&transform_single_url(url_slice, clear_urls, fix_embeds));
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn random_filename(original: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E3779B97F4A7C15);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut x = nanos ^ seq.wrapping_mul(0xBF58476D1CE4E5B9);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58476D1CE4E5B9);
    x ^= x >> 27;
    let stem = format!("{:08x}", (x as u32));
    match original.rsplit_once('.') {
        Some((_, ext)) if !ext.is_empty() && ext.len() <= 10 && ext.chars().all(|c| c.is_ascii_alphanumeric()) => {
            format!("{}.{}", stem, ext)
        }
        _ => stem,
    }
}

fn notify_windows(title: &str, body: &str) {
    use std::os::windows::process::CommandExt;
    let t = title.replace('\'', "''").replace('"', "");
    let b = body.replace('\'', "''").replace('"', "");
    let ps = format!(
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; \
         $xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); \
         $nodes = $xml.GetElementsByTagName('text'); \
         $nodes.Item(0).AppendChild($xml.CreateTextNode('{t}')) | Out-Null; \
         $nodes.Item(1).AppendChild($xml.CreateTextNode('{b}')) | Out-Null; \
         $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('PhoenixMod').Show($toast)"
    );
    let _ = std::process::Command::new("powershell")
        .creation_flags(crate::setup::CREATE_NO_WINDOW)
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
        .spawn();
}
