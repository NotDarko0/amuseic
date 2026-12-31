use amuseic_engine::settings::CoreSettings;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::ops::{Deref, DerefMut};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopSettings {
    pub active_theme_id: String,
    pub allow_custom_qml_slots: bool,
    pub theme_debug_enabled: bool,
    pub theme_configs: Map<String, Value>,
    pub mini_player_on_top: bool,
    pub ambient_page_tint: bool,
    pub sidebar_blur_bleed: bool,
    pub glass_tint_opacity: f64,
    pub glass_blur_strength: f64,
    pub glass_saturation: f64,
    pub right_panel_width: i32,
    pub lyrics_renderer: String,
    pub discord_rpc_enabled: bool,
    pub discord_client_id: String,
    pub discord_details_format: String,
    pub discord_state_format: String,
    pub discord_large_text_format: String,
    pub discord_show_timestamps: bool,
    pub discord_show_artwork: bool,
    pub discord_show_when_paused: bool,
    pub discord_show_button: bool,
    pub discord_activity_type: i32,
    pub window_width: i32,
    pub window_height: i32,
    pub window_x: i32,
    pub window_y: i32,
    pub window_has_position: bool,
    pub window_maximized: bool,
    pub ui_scale: f64,
    pub fullscreen_right_pane_mode: String,
    pub lyrics_drawer_open: bool,
    pub queue_drawer_open: bool,
    pub update_channel: String,
    pub auto_check_updates: bool,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            active_theme_id: "default".into(),
            allow_custom_qml_slots: false,
            theme_debug_enabled: false,
            theme_configs: Map::new(),
            mini_player_on_top: false,
            ambient_page_tint: true,
            sidebar_blur_bleed: true,
            glass_tint_opacity: 0.42,
            glass_blur_strength: 0.90,
            glass_saturation: 1.85,
            right_panel_width: 320,
            lyrics_renderer: "youly".into(),
            discord_rpc_enabled: false,
            discord_client_id: String::new(),
            discord_details_format: "{title}".into(),
            discord_state_format: "{artist}".into(),
            discord_large_text_format: "{album}".into(),
            discord_show_timestamps: true,
            discord_show_artwork: true,
            discord_show_when_paused: false,
            discord_show_button: true,
            discord_activity_type: 2,
            window_width: 1200,
            window_height: 800,
            window_x: 0,
            window_y: 0,
            window_has_position: false,
            window_maximized: false,
            ui_scale: 1.0,
            fullscreen_right_pane_mode: "lyrics".into(),
            lyrics_drawer_open: false,
            queue_drawer_open: false,
            update_channel: "stable".into(),
            auto_check_updates: true,
        }
    }
}

impl DesktopSettings {
    pub fn validate(&mut self) {
        if self.active_theme_id.trim().is_empty() {
            self.active_theme_id = "default".into();
        }
        self.glass_tint_opacity = self.glass_tint_opacity.clamp(0.15, 0.85);
        self.glass_blur_strength = self.glass_blur_strength.clamp(0.20, 1.0);
        self.glass_saturation = self.glass_saturation.clamp(0.60, 2.4);
        self.right_panel_width = self.right_panel_width.clamp(280, 440);
        if self.lyrics_renderer != "youly" && self.lyrics_renderer != "yourLyrics" {
            self.lyrics_renderer = "youly".into();
        }
        if self.discord_state_format == "{artist} — {album}" {
            self.discord_state_format = "{artist}".into();
        }
        self.discord_activity_type = if self.discord_activity_type == 0 {
            0
        } else {
            2
        };
        if self.window_width < 320 {
            self.window_width = 1200;
        }
        if self.window_height < 480 {
            self.window_height = 800;
        }
        if !matches!(
            self.fullscreen_right_pane_mode.as_str(),
            "lyrics" | "queue" | "clean"
        ) {
            self.fullscreen_right_pane_mode = "lyrics".into();
        }
        if self.update_channel != "stable" && self.update_channel != "nightly" {
            self.update_channel = "stable".into();
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    #[serde(flatten)]
    pub core: CoreSettings,
    #[serde(flatten)]
    pub desktop: DesktopSettings,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Deref for AppSettings {
    type Target = CoreSettings;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl DerefMut for AppSettings {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}

impl AppSettings {
    pub fn validate(&mut self) {
        self.core.validate(Some(&self.extra));
        self.desktop.validate();
    }

    pub fn load_from_json_str(raw: &str) -> Self {
        let mut s: Self = serde_json::from_str(raw).unwrap_or_default();
        s.validate();
        s
    }

    pub fn load_from_path(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(raw) => Self::load_from_json_str(&raw),
            Err(_) => Self::default(),
        }
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        let mut sanitized = self.clone();
        sanitized.validate();
        let bytes = serde_json::to_vec(&sanitized).map_err(|e| e.to_string())?;
        amuseic_engine::external_lyrics::atomic_write(path, &bytes).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_round_trip() {
        let def = AppSettings::default();
        let json = serde_json::to_string(&def).expect("serialize default");
        let parsed = AppSettings::load_from_json_str(&json);
        assert_eq!(parsed.song_cache_max_mb, 512);
        assert_eq!(parsed.desktop.glass_tint_opacity, 0.42);
        assert_eq!(parsed.eq_bands.len(), 10);
        assert_eq!(parsed.wrapper_enabled, Some(false));
    }

    #[test]
    fn startup_route_keeps_known_routes_and_rejects_unknown() {
        let mut settings = AppSettings::default();
        assert_eq!(settings.startup_route, "/home");

        settings.startup_route = "/library/recently-added".into();
        settings.validate();
        assert_eq!(settings.startup_route, "/library/recently-added");

        settings.startup_route = "/not-a-route".into();
        settings.validate();
        assert_eq!(settings.startup_route, "/home");

        let parsed = AppSettings::load_from_json_str(r#"{"startupRoute":"/library/songs"}"#);
        assert_eq!(parsed.startup_route, "/library/songs");
    }

    #[test]
    fn legacy_settings_compatibility_and_clamping() {
        let raw = r#"{
            "glassTintOpacity": 5.0,
            "lyricsFontSize": 99,
            "songCacheMaxMb": 10,
            "castTvBitrateKbps": 7300,
            "temariServerUrl": "http://127.0.0.1:12340",
            "discordStateFormat": "{artist} — {album}",
            "customLegacyKey": "preserved"
        }"#;
        let parsed = AppSettings::load_from_json_str(raw);
        assert_eq!(parsed.desktop.glass_tint_opacity, 0.85);
        assert_eq!(parsed.lyrics_font_size, 36);
        assert_eq!(parsed.song_cache_max_mb, 64);
        assert_eq!(parsed.cast_tv_bitrate_kbps, 7500);
        assert_eq!(parsed.wrapper_url, "http://127.0.0.1:12340");
        assert_eq!(parsed.wrapper_enabled, Some(true));
        assert_eq!(parsed.desktop.discord_state_format, "{artist}");
        assert_eq!(
            parsed.extra.get("customLegacyKey").and_then(Value::as_str),
            Some("preserved")
        );
    }
}
