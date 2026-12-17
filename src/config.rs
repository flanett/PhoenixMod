use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub listen_addr: String,
    pub upstream_api: String,
    pub upstream_gateway: String,
    pub upstream_proxy: String,
    pub plugins: PluginsConfig,
    pub message_logger: MessageLoggerConfig,
    pub fake_nitro: FakeNitroConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginsConfig {
    pub no_track: bool,
    pub message_logger: bool,
    pub show_me_your_name: bool,
    pub show_hidden_channels: bool,
    pub fake_nitro: bool,
    pub silent_typing: bool,
    pub no_reply_mention: bool,
    pub fix_embeds: bool,
    pub clear_urls: bool,
    pub relationship_notifier: bool,
    pub anonymise_file_names: bool,
    pub white_nicknames: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FakeNitroConfig {
    pub emoji_size: u32,
    pub sticker_size: u32,
    pub spoof_premium_client: bool,
    pub enable_emoji_bypass: bool,
    pub enable_sticker_bypass: bool,
}

impl Default for FakeNitroConfig {
    fn default() -> Self {
        Self {
            emoji_size: 48,
            sticker_size: 160,
            spoof_premium_client: true,
            enable_emoji_bypass: true,
            enable_sticker_bypass: true,
        }
    }
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            no_track: true,
            message_logger: true,
            show_me_your_name: true,
            show_hidden_channels: true,
            fake_nitro: true,
            silent_typing: true,
            no_reply_mention: true,
            fix_embeds: true,
            clear_urls: true,
            relationship_notifier: true,
            anonymise_file_names: true,
            white_nicknames: true,
        }
    }
}

impl Default for MessageLoggerConfig {
    fn default() -> Self {
        Self {
            log_file: "deleted_messages.jsonl".into(),
            keep_deleted_in_chat: true,
            show_edit_history: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageLoggerConfig {
    pub log_file: String,
    pub keep_deleted_in_chat: bool,
    pub show_edit_history: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen_addr: "127.0.0.1:443".into(),
            upstream_api: "https://discord.com".into(),
            upstream_gateway: "wss://gateway.discord.gg".into(),
            upstream_proxy: String::new(),
            plugins: PluginsConfig::default(),
            message_logger: MessageLoggerConfig::default(),
            fake_nitro: FakeNitroConfig::default(),
        }
    }
}

impl Config {
    pub fn load_or_create(path: &Path) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(cfg) = toml::from_str::<Config>(&raw) {
                return cfg;
            }
        }
        let cfg = Self::default();
        if let Ok(serialized) = toml::to_string_pretty(&cfg) {
            let _ = fs::write(path, serialized);
        }
        cfg
    }
}
