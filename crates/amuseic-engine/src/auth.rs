use crate::events::{EngineEvent, emit_event};
use crate::library_sync::{reset_library_sync, spawn_library_sync};
use crate::state::{
    current_locale, set_shared_storefront, shared_controller, shared_hls_backend,
    shared_library_store, sync_storefront_supported_languages,
};
use amuseic_api::client::AmpClient;
use amuseic_api::endpoints;
use amuseic_api::pins;
use amuseic_core::models::{AccountSummary, LockupItem, PinItem, TrackItem};
use amuseic_musickit::library_store::LibraryDetailKind;
use amuseic_musickit::storekit::{AuthorizationStatus, StoreKit};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub fn apple_account_2fa_sender() -> &'static Mutex<Option<std::sync::mpsc::Sender<String>>> {
    static TX: OnceLock<Mutex<Option<std::sync::mpsc::Sender<String>>>> = OnceLock::new();
    TX.get_or_init(|| Mutex::new(None))
}

pub type PlaylistAddKey = (String, Vec<String>);
pub type LibraryAddKey = (String, String);

pub fn in_flight_playlist_adds() -> &'static Mutex<HashSet<PlaylistAddKey>> {
    static SET: OnceLock<Mutex<HashSet<PlaylistAddKey>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

pub struct InFlightPlaylistAddGuard {
    pub key: PlaylistAddKey,
}

impl Drop for InFlightPlaylistAddGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = in_flight_playlist_adds().lock() {
            set.remove(&self.key);
        }
    }
}

pub fn in_flight_library_adds() -> &'static Mutex<HashSet<LibraryAddKey>> {
    static SET: OnceLock<Mutex<HashSet<LibraryAddKey>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

pub struct InFlightLibraryAddGuard {
    pub key: LibraryAddKey,
}

impl Drop for InFlightLibraryAddGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = in_flight_library_adds().lock() {
            set.remove(&self.key);
        }
    }
}

pub struct HydratedSession {
    pub is_authenticated: bool,
    pub authorization_status: AuthorizationStatus,
    pub storefront: String,
    pub language: String,
    pub summary: Option<AccountSummary>,
    pub pins: Vec<PinItem>,
    pub playlists: Option<Vec<LockupItem>>,
    pub social_badging: serde_json::Value,
}

pub async fn hydrate_session(client: &AmpClient, sk: &StoreKit) -> HydratedSession {
    if let Some(tok) = sk.user_token().await {
        client.set_user_token(Some(tok)).await;
    }
    let summary = sk.me().await.ok();
    let sf = sk.storefront_country_code().await;
    set_shared_storefront(&sf);
    // A fresh sign-in may be a different account: drop the cached library and
    // build this account's snapshot from scratch.
    reset_library_sync();
    spawn_library_sync(true);
    sync_storefront_supported_languages(client).await;
    let (sf, lang) = current_locale();
    shared_controller().set_locale(&sf, &lang).await;
    let pins = pins::get_library_pins(client, &lang)
        .await
        .unwrap_or_default();
    let daap_signed_in = shared_hls_backend().apple_store().is_signed_in();
    let playlists = if daap_signed_in {
        None
    } else {
        let list = endpoints::fetch_library_all_playlists(client, &lang)
            .await
            .ok()
            .and_then(|p| p.shelves.into_iter().next())
            .map(|s| s.items)
            .unwrap_or_default();
        if !list.is_empty() {
            shared_library_store().save_playlists(list.clone());
        }
        Some(list)
    };
    let authorization_status = sk.authorization_status().await;
    let is_authenticated = authorization_status.is_authorized();
    let social_badging = endpoints::fetch_resolved_social_badging_map(client, &sf, &lang, false)
        .await
        .unwrap_or_else(|_| serde_json::json!({}));

    emit_event(EngineEvent::AuthChanged {
        authenticated: is_authenticated,
        storefront: sf.clone(),
        language: lang.clone(),
    });

    HydratedSession {
        is_authenticated,
        authorization_status,
        storefront: sf,
        language: lang,
        summary,
        pins,
        playlists,
        social_badging,
    }
}

/// `liked_state` is the DAAP value: 1 none, 2 favourite, 3 suggest less.
pub async fn set_daap_liked_state(
    apple_store: &Arc<amuseic_apple_auth::AppleMusicStore>,
    kind: &str,
    id: &str,
    lang: &str,
    liked_state: u8,
) -> Result<
    Result<amuseic_apple_auth::daap::DaapMutationResult, amuseic_apple_auth::AppleStoreError>,
    tokio::task::JoinError,
> {
    let favorited = liked_state == 2;
    let is_playlist = kind.contains("playlist") || id.starts_with("p.") || id.starts_with("pl.");
    let is_artist = kind.contains("artist") || id.starts_with("r.");
    if is_playlist {
        let meta = resolve_playlist_collab_meta(id, lang);
        let store_bg = Arc::clone(apple_store);
        let gid = meta.global_id.clone();
        let name = meta.playlist_name.clone();
        let id_bg = id.to_owned();
        tokio::task::spawn_blocking(move || {
            store_bg
                .daap_set_playlist_liked_state(&gid, &name, liked_state)
                .or_else(|err| {
                    if favorited {
                        store_bg.daap_add_favorite(&id_bg)
                    } else {
                        Err(err)
                    }
                })
        })
        .await
    } else if is_artist {
        let daap_hint = shared_library_store()
            .find_daap_ids_for_ref(id)
            .into_iter()
            .next();
        let store_bg = Arc::clone(apple_store);
        let id_bg = id.to_owned();
        tokio::task::spawn_blocking(move || {
            if let Some(artist_cloud_id) = daap_hint {
                store_bg
                    .daap_set_artist_liked_state(artist_cloud_id, liked_state)
                    .or_else(|err| {
                        if favorited {
                            store_bg.daap_add_favorite(&id_bg)
                        } else {
                            Err(err)
                        }
                    })
            } else if favorited {
                store_bg.daap_add_favorite(&id_bg)
            } else {
                Err(amuseic_apple_auth::AppleStoreError::Store(format!(
                    "DAAP artist cloud id not found for {id_bg}"
                )))
            }
        })
        .await
    } else {
        let daap_hint = shared_library_store()
            .find_daap_ids_for_ref(id)
            .into_iter()
            .next();
        let store_bg = Arc::clone(apple_store);
        let id_bg = id.to_owned();
        tokio::task::spawn_blocking(move || {
            if favorited && daap_hint.is_none() && id_bg.bytes().all(|b| b.is_ascii_digit()) {
                store_bg.daap_add_favorite(&id_bg)
            } else {
                store_bg
                    .daap_set_item_liked_state(&id_bg, daap_hint, liked_state)
                    .or_else(|err| {
                        if favorited {
                            store_bg.daap_add_favorite(&id_bg)
                        } else {
                            Err(err)
                        }
                    })
            }
        })
        .await
    }
}

pub fn daap_add_target(kind: &str, id: &str) -> Option<amuseic_apple_auth::DaapAddTarget> {
    let is_container = kind.contains("playlist") || id.starts_with("pl.");
    match id.parse::<u64>() {
        Ok(adam_id) if adam_id > 0 => Some(amuseic_apple_auth::DaapAddTarget::AdamId {
            adam_id,
            is_container,
        }),
        _ if is_container => Some(amuseic_apple_auth::DaapAddTarget::PlaylistGlobalId(
            id.to_owned(),
        )),
        _ => None,
    }
}

pub fn normalize_catalog_type(kind: &str) -> String {
    match kind {
        "library-albums" => "albums".into(),
        "library-songs" => "songs".into(),
        "library-playlists" => "playlists".into(),
        "library-music-videos" => "music-videos".into(),
        other => other.to_owned(),
    }
}

pub fn resolve_local_file_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let stripped =
            if cfg!(windows) && rest.starts_with('/') && rest.as_bytes().get(2) == Some(&b':') {
                &rest[1..]
            } else {
                rest
            };
        let mut out = Vec::with_capacity(stripped.len());
        let bytes = stripped.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (
                    (bytes[i + 1] as char).to_digit(16),
                    (bytes[i + 2] as char).to_digit(16),
                )
            {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        }
        return PathBuf::from(String::from_utf8_lossy(&out).into_owned());
    }
    PathBuf::from(trimmed)
}

pub fn cleanup_temp_cropped_artwork(path: &Path) {
    let temp_dir = std::env::temp_dir();
    let is_temp_crop = path.parent() == Some(temp_dir.as_path())
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("amuseic-playlist-crop-"));
    if is_temp_crop {
        let _ = std::fs::remove_file(path);
    }
}

pub fn playlist_has_artwork(items: &[LockupItem], playlist_id: &str) -> bool {
    for item in items {
        if item.id == playlist_id {
            return !item.artwork_url.trim().is_empty();
        }
        if !item.children.is_empty() && playlist_has_artwork(&item.children, playlist_id) {
            return true;
        }
    }
    false
}

pub struct PlaylistCollabMeta {
    pub is_collaborative: bool,
    pub is_collaborative_host: bool,
    pub can_edit: bool,
    pub playlist_name: String,
    pub global_id: String,
    pub cached_tracks: Vec<TrackItem>,
}

pub fn find_lockup_item<'a>(items: &'a [LockupItem], id: &str) -> Option<&'a LockupItem> {
    for item in items {
        if item.id == id {
            return Some(item);
        }
        if !item.children.is_empty()
            && let Some(found) = find_lockup_item(&item.children, id)
        {
            return Some(found);
        }
    }
    None
}

pub fn resolve_playlist_collab_meta(playlist_id: &str, lang: &str) -> PlaylistCollabMeta {
    let lib = shared_library_store();
    let detail = lib.get_detail(LibraryDetailKind::Playlist, playlist_id, lang);
    let mut is_collaborative = detail.as_ref().is_some_and(|d| d.has_collaboration);
    let mut is_collaborative_host = detail.as_ref().is_some_and(|d| d.is_collaborative_host);
    let mut can_edit = detail.as_ref().is_some_and(|d| d.can_edit);
    let mut playlist_name = detail.as_ref().map(|d| d.title.clone()).unwrap_or_default();
    let mut global_id = detail
        .as_ref()
        .map(|d| d.catalog_id.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| playlist_id.to_owned());
    let cached_tracks = detail.map(|d| d.tracks).unwrap_or_default();

    if let Some(items) = lib.playlists_items()
        && let Some(item) = find_lockup_item(&items, playlist_id)
    {
        if item.has_collaboration {
            is_collaborative = true;
        }
        if item.is_collaborative_host {
            is_collaborative_host = true;
        }
        if item.can_edit {
            can_edit = true;
        }
        if !global_id.starts_with("pl.") && item.catalog_id.starts_with("pl.") {
            global_id = item.catalog_id.clone();
        }
        if playlist_name.is_empty() {
            playlist_name = item.title.clone();
        }
    }
    if global_id.is_empty() {
        global_id = playlist_id.to_owned();
    }
    PlaylistCollabMeta {
        is_collaborative,
        is_collaborative_host,
        can_edit,
        playlist_name,
        global_id,
        cached_tracks,
    }
}

pub async fn resolve_playlist_global_id_async(
    client: &AmpClient,
    lang: &str,
    playlist_id: &str,
    name_hint: &str,
) -> (String, String) {
    let meta = resolve_playlist_collab_meta(playlist_id, lang);
    let mut global_id = meta.global_id;
    let mut name = if !name_hint.trim().is_empty() {
        name_hint.trim().to_owned()
    } else {
        meta.playlist_name
    };
    if global_id.starts_with("pl.") || shared_hls_backend().apple_store().is_signed_in() {
        return (global_id, name);
    }
    let (sf, _) = current_locale();
    if let Ok(page) =
        endpoints::fetch_library_playlist_detail_for_storefront(client, &sf, lang, playlist_id)
            .await
    {
        if !page.catalog_id.is_empty() {
            global_id = page.catalog_id;
        }
        if name.is_empty() {
            name = page.title;
        }
    }
    (global_id, name)
}

pub fn resolve_collab_remove_targets(
    track_ids: &[String],
    cached_tracks: &[TrackItem],
) -> Vec<(Option<usize>, Option<i64>)> {
    let mut out = Vec::with_capacity(track_ids.len());
    for raw in track_ids {
        let trimmed = raw.trim();
        let idx = cached_tracks
            .iter()
            .position(|t| t.id == trimmed || (!t.catalog_id.is_empty() && t.catalog_id == trimmed));
        let adam_hint = idx
            .and_then(|i| cached_tracks.get(i))
            .and_then(|t| {
                t.catalog_id
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .or_else(|| t.id.trim().parse::<i64>().ok())
            })
            .or_else(|| trimmed.parse::<i64>().ok())
            .filter(|&id| id > 0);
        out.push((idx, adam_hint));
    }
    out
}

pub fn resolve_daap_playlist_track_refs_from_tracks(
    tracks: &[TrackItem],
) -> Vec<amuseic_apple_auth::DaapPlaylistTrackRef> {
    let lib_store = shared_library_store();
    let mut out = Vec::with_capacity(tracks.len());
    for t in tracks {
        if let Some(daap_id) = lib_store.find_daap_ids_for_ref(&t.id).into_iter().next() {
            out.push(amuseic_apple_auth::DaapPlaylistTrackRef::DaapId(daap_id));
        } else if let Ok(n) = t.catalog_id.trim().parse::<u64>()
            && n > 0
        {
            out.push(amuseic_apple_auth::DaapPlaylistTrackRef::AdamId(n));
        } else if let Ok(n) = t.id.trim().parse::<u64>()
            && n > 0
        {
            out.push(amuseic_apple_auth::DaapPlaylistTrackRef::AdamId(n));
        }
    }
    out
}

pub async fn resolve_numeric_adam_ids(
    client: &AmpClient,
    lang: &str,
    raw_ids: &[String],
    cached_tracks: &[TrackItem],
) -> Vec<i64> {
    let mut out = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let trimmed = raw.trim();
        if let Ok(n) = trimmed.parse::<i64>()
            && n > 0
        {
            out.push(n);
            continue;
        }
        if let Some(found) = cached_tracks.iter().find(|t| t.id == trimmed)
            && let Ok(n) = found.catalog_id.trim().parse::<i64>()
            && n > 0
        {
            out.push(n);
            continue;
        }
        let lib_store = shared_library_store();
        if let Some(found) = lib_store.song(trimmed)
            && let Ok(n) = found.catalog_id.trim().parse::<i64>()
            && n > 0
        {
            out.push(n);
            continue;
        }
        if let Some(mv_page) = lib_store.music_videos_page()
            && let Some(found) = mv_page.tracks.iter().find(|t| t.id == trimmed)
            && let Ok(n) = found.catalog_id.trim().parse::<i64>()
            && n > 0
        {
            out.push(n);
            continue;
        }
        if trimmed.starts_with("i.") && !shared_hls_backend().apple_store().is_signed_in() {
            let query = amuseic_api::query::AmpQuery::new(lang).param("include", "catalog");
            if let Ok(val) = client
                .get_json(&format!("/v1/me/library/songs/{trimmed}"), &query)
                .await
                && let Some(cat_id) = val
                    .pointer("/data/0/relationships/catalog/data/0/id")
                    .or_else(|| val.pointer("/data/0/attributes/playParams/catalogId"))
                    .and_then(serde_json::Value::as_str)
                && let Ok(n) = cat_id.trim().parse::<i64>()
                && n > 0
            {
                out.push(n);
            }
        }
    }
    out
}

pub async fn invalidate_amp_playlist_caches(client: &AmpClient, pid: &str) {
    client
        .invalidate_cache_containing("/me/library/playlist-folders")
        .await;
    client
        .invalidate_cache_containing("/me/library/playlists")
        .await;
    client.invalidate_cache_containing(pid).await;
}

pub async fn invalidate_playlist_caches(client: &AmpClient, pid: &str) {
    shared_library_store().invalidate_detail(LibraryDetailKind::Playlist, pid);
    invalidate_amp_playlist_caches(client, pid).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_catalog_type_maps_library_kinds() {
        assert_eq!(normalize_catalog_type("library-albums"), "albums");
        assert_eq!(normalize_catalog_type("library-songs"), "songs");
        assert_eq!(normalize_catalog_type("library-playlists"), "playlists");
        assert_eq!(
            normalize_catalog_type("library-music-videos"),
            "music-videos"
        );
        assert_eq!(normalize_catalog_type("artists"), "artists");
    }

    #[test]
    fn daap_add_target_parses_numeric_and_playlist_global_ids() {
        assert!(matches!(
            daap_add_target("songs", "12345"),
            Some(amuseic_apple_auth::DaapAddTarget::AdamId {
                adam_id: 12345,
                is_container: false
            })
        ));
        assert!(matches!(
            daap_add_target("playlists", "pl.abc"),
            Some(amuseic_apple_auth::DaapAddTarget::PlaylistGlobalId(ref id)) if id == "pl.abc"
        ));
        assert!(daap_add_target("songs", "i.notanumber").is_none());
    }

    #[test]
    fn resolve_local_file_path_decodes_file_urls() {
        assert_eq!(
            resolve_local_file_path("file:///tmp/my%20cover.png"),
            PathBuf::from("/tmp/my cover.png")
        );
        assert_eq!(
            resolve_local_file_path("/tmp/plain.png"),
            PathBuf::from("/tmp/plain.png")
        );
    }
}
