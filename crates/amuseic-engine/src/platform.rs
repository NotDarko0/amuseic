use amuseic_musickit::storekit::{CredentialStore, KeychainWithFallbackStore};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

pub type SavedLyricsLoader = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct PlatformContext {
    pub data_dir: Option<PathBuf>,
    pub instance_data_dir: Option<PathBuf>,
    pub cache_dir: PathBuf,
    pub credential_store: Arc<dyn CredentialStore>,
    pub preferred_language: Option<String>,
    pub hidden_window_mode: bool,
    pub saved_lyrics_loader: Option<SavedLyricsLoader>,
}

impl PlatformContext {
    pub fn desktop_default() -> Self {
        let data_dir = desktop_app_support_dir();
        let instance_data_dir = data_dir
            .clone()
            .map(amuseic_musickit::offline::instance_dir_for);
        let cache_dir = desktop_cache_dir();
        let credential_store: Arc<dyn CredentialStore> =
            Arc::new(KeychainWithFallbackStore::default());
        let hidden_window_mode = std::env::var("AMUSEIC_HIDDEN_WINDOW").is_ok_and(|v| v == "1");
        Self {
            data_dir,
            instance_data_dir,
            cache_dir,
            credential_store,
            preferred_language: None,
            hidden_window_mode,
            saved_lyrics_loader: None,
        }
    }

    pub fn with_preferred_language(mut self, lang: Option<String>) -> Self {
        self.preferred_language = lang.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn with_saved_lyrics_loader(mut self, loader: Option<SavedLyricsLoader>) -> Self {
        self.saved_lyrics_loader = loader;
        self
    }
}

static PLATFORM: OnceLock<PlatformContext> = OnceLock::new();
static DEFAULT_PLATFORM: OnceLock<PlatformContext> = OnceLock::new();

pub fn init_platform(ctx: PlatformContext) -> Result<(), Box<PlatformContext>> {
    PLATFORM.set(ctx).map_err(Box::new)
}

pub fn platform() -> &'static PlatformContext {
    PLATFORM
        .get()
        .unwrap_or_else(|| DEFAULT_PLATFORM.get_or_init(PlatformContext::desktop_default))
}

fn desktop_app_support_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return Some(
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("amuseic"),
            );
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.trim().is_empty() {
                return Some(PathBuf::from(appdata).join("amuseic"));
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return Some(PathBuf::from(profile).join(".config").join("amuseic"));
            }
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("amuseic"));
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config").join("amuseic"))
}

fn desktop_cache_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("Library")
            .join("Caches")
            .join("amuseic")
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("amuseic"))
            .unwrap_or_else(|| {
                std::env::var_os("USERPROFILE")
                    .or_else(|| std::env::var_os("HOME"))
                    .map(PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir)
                    .join(".cache")
                    .join("amuseic")
            })
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("amuseic"))
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir)
                    .join(".cache")
                    .join("amuseic")
            })
    }
}
