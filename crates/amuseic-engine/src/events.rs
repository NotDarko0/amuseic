use amuseic_core::models::LockupItem;
use amuseic_musickit::library_store::LibrarySyncProgress;
use std::sync::OnceLock;
use tokio::sync::broadcast;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Error,
}

#[derive(Debug, Clone)]
pub enum EngineCommand {
    ClearLyricsCache,
    ClearAnimatedArtworkCache,
    SetLocale {
        storefront: String,
        language: String,
    },
    SetStorefront(String),
    SyncLibrary {
        force_full: bool,
    },
    ResetLibrarySync,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    LocaleChanged {
        storefront: String,
        language: String,
    },
    SessionBootReady,
    Log {
        level: LogLevel,
        scope: String,
        message: String,
    },
    IntegrationStatusChanged {
        discord: String,
        lastfm: String,
        listenbrainz: String,
    },
    LyricsLoaded {
        song_id: String,
        provider: String,
        has_lyrics: bool,
    },
    LibrarySyncProgress(LibrarySyncProgress),
    LibraryRefreshed {
        playlists: Option<Vec<LockupItem>>,
    },
    AuthChanged {
        authenticated: bool,
        storefront: String,
        language: String,
    },
}

pub fn shared_event_bus() -> &'static broadcast::Sender<EngineEvent> {
    static BUS: OnceLock<broadcast::Sender<EngineEvent>> = OnceLock::new();
    BUS.get_or_init(|| broadcast::channel(256).0)
}

pub fn subscribe_events() -> broadcast::Receiver<EngineEvent> {
    shared_event_bus().subscribe()
}

pub fn emit_event(event: EngineEvent) {
    let _ = shared_event_bus().send(event);
}

pub fn dispatch(cmd: EngineCommand) {
    match cmd {
        EngineCommand::ClearLyricsCache => {
            crate::external_lyrics::clear_all_lyrics_caches();
        }
        EngineCommand::ClearAnimatedArtworkCache => {
            crate::animated_artwork_cache::clear_cache();
        }
        EngineCommand::SetLocale {
            storefront,
            language,
        } => {
            crate::state::set_shared_locale(&storefront, &language);
        }
        EngineCommand::SetStorefront(sf) => {
            crate::state::set_shared_storefront(&sf);
        }
        EngineCommand::SyncLibrary { force_full } => {
            crate::library_sync::spawn_library_sync(force_full);
        }
        EngineCommand::ResetLibrarySync => {
            crate::library_sync::reset_library_sync();
        }
    }
}
