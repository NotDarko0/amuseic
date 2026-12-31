use crate::library_db::{ContainerItemInput, LibraryDb, SongFilter, StoredPin};
use amuseic_core::artwork::{is_custom_artwork, signed_artwork_expiry_unix};
use amuseic_core::library_search::{LibraryQuery, SEARCH_RESULT_LIMIT};
use amuseic_core::models::{LockupItem, PageData, PlaylistCollaborator, ShelfSection, TrackItem};
use amuseic_core::router::Route;
use amuseic_core::song_list::{Song, SongList, SongListBuilder};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const LIBRARY_STORE_VERSION: u32 = 2;
pub const DAAP_CONTAINER_SCHEMA_VERSION: u32 = 14;
/// Apple's ID for the top level of the playlist list, outside any folder.
const PLAYLISTS_ROOT_ID: &str = "p.playlistsroot";
/// Raise it when a sync starts to store more about each song or album. The next sync is then a full one.
const DAAP_ITEM_SCHEMA_VERSION: u32 = 4;
pub const DETAIL_STORE_VERSION: u32 = 12;
pub const FULL_RECONCILE_TTL_SECS: u64 = 24 * 3600;
pub const RECENTLY_ADDED_PROBE_LIMIT: usize = 15;
/// Longer than the periodic sync interval, so covers are renewed before they expire.
const ARTWORK_RENEWAL_MARGIN_SECS: u64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryCollection {
    Playlists,
    MadeForYou,
    RecentlyAdded,
    Albums,
    Artists,
    Songs,
    MusicVideos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SongSortKey {
    Title,
    Artist,
    Album,
    Time,
    DateAdded,
}

/// Order of the Songs page. `LibraryPage.qml` sorts the loaded songs by the same rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SongSort {
    pub key: SongSortKey,
    pub ascending: bool,
}

impl Default for SongSort {
    fn default() -> Self {
        Self {
            key: SongSortKey::Title,
            ascending: true,
        }
    }
}

impl SongSort {
    /// `key` is a sort key of `LibraryPage.qml`. `None` when it is not a known one.
    pub fn parse(key: &str, ascending: bool) -> Option<Self> {
        let key = match key {
            "title" => SongSortKey::Title,
            "artist" => SongSortKey::Artist,
            "album" => SongSortKey::Album,
            "time" => SongSortKey::Time,
            "dateAdded" => SongSortKey::DateAdded,
            _ => return None,
        };
        Some(Self { key, ascending })
    }

    /// `sort` value for Apple's library songs request. Apple rejects any other value.
    pub fn api_param(self) -> Option<&'static str> {
        match (self.key, self.ascending) {
            (SongSortKey::Title, true) => Some("name"),
            (SongSortKey::Title, false) => Some("-name"),
            (SongSortKey::DateAdded, true) => Some("dateAdded"),
            (SongSortKey::DateAdded, false) => Some("-dateAdded"),
            (SongSortKey::Artist | SongSortKey::Album | SongSortKey::Time, _) => None,
        }
    }

    fn apply(self, songs: &mut [Song<'_>]) {
        match self.key {
            SongSortKey::Title => self.sort_by(songs, |song| song.title().to_lowercase()),
            SongSortKey::Artist => self.sort_by(songs, |song| song.artist_name().to_lowercase()),
            SongSortKey::Album => self.sort_by(songs, |song| song.album_name().to_lowercase()),
            SongSortKey::Time => self.sort_by(songs, |song| song.duration_ms()),
            SongSortKey::DateAdded => self.sort_by(songs, |song| {
                (song.date_added_unix(), song.title().to_lowercase())
            }),
        }
    }

    fn sort_by<K: Ord>(self, songs: &mut [Song<'_>], key: impl Fn(&Song<'_>) -> K) {
        if self.ascending {
            songs.sort_by_cached_key(key);
        } else {
            songs.sort_by_cached_key(|song| Reverse(key(song)));
        }
    }
}

impl LibraryCollection {
    pub const ALL: [LibraryCollection; 7] = [
        LibraryCollection::Playlists,
        LibraryCollection::MadeForYou,
        LibraryCollection::RecentlyAdded,
        LibraryCollection::Albums,
        LibraryCollection::Artists,
        LibraryCollection::Songs,
        LibraryCollection::MusicVideos,
    ];

    pub fn stage_key(self) -> &'static str {
        match self {
            Self::Playlists => "playlists",
            Self::MadeForYou => "made_for_you",
            Self::RecentlyAdded => "recently_added",
            Self::Albums => "albums",
            Self::Artists => "artists",
            Self::Songs => "songs",
            Self::MusicVideos => "music_videos",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryDetailKind {
    Album,
    Artist,
    Playlist,
    PlaylistFolder,
}

impl LibraryDetailKind {
    pub fn file_prefix(self) -> &'static str {
        match self {
            Self::Album => "album",
            Self::Artist => "artist",
            Self::Playlist => "playlist",
            Self::PlaylistFolder => "folder",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibrarySyncMeta {
    pub version: u32,
    pub lang: String,
    pub last_full_sync_unix: u64,
    pub last_probe_unix: u64,
    pub songs_total: Option<u64>,
    pub albums_total: Option<u64>,
    pub artists_total: Option<u64>,
    pub music_videos_total: Option<u64>,
    pub recent_top_ids: Vec<String>,
    pub playlist_fingerprints: Vec<(String, String)>,
    #[serde(default)]
    pub daap_revision: Option<u32>,
    #[serde(default)]
    pub daap_item_id_map: HashMap<u32, String>,
    #[serde(default)]
    pub daap_container_id_map: HashMap<u32, String>,
    #[serde(default)]
    pub daap_container_schema_version: u32,
    #[serde(default)]
    pub daap_item_schema_version: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryProbeSnapshot {
    pub songs_total: Option<u64>,
    pub albums_total: Option<u64>,
    pub artists_total: Option<u64>,
    pub music_videos_total: Option<u64>,
    pub recent_top_ids: Vec<String>,
    pub playlist_fingerprints: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibrarySyncProgress {
    pub active: bool,
    pub stage: String,
    pub progress: f64,
    pub completed_steps: u32,
    pub total_steps: u32,
    pub last_sync_unix: u64,
    pub error: String,
}

impl Default for LibrarySyncProgress {
    fn default() -> Self {
        Self {
            active: false,
            stage: "idle".into(),
            progress: 0.0,
            completed_steps: 0,
            total_steps: 0,
            last_sync_unix: 0,
            error: String::new(),
        }
    }
}

/// Lyrics the user saved with a library song. `text` is `None` until it was downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLyrics {
    pub token: String,
    pub text: Option<String>,
}

pub struct LibraryStore {
    root_dir: Option<PathBuf>,
    db: RwLock<Option<LibraryDb>>,
    progress: RwLock<LibrarySyncProgress>,
    /// A song of each album and artist that was edited, by the ID of the album or artist.
    edited_pages: RwLock<HashMap<String, String>>,
    /// Items the user deleted that Apple has not confirmed yet, by library or catalog ID.
    hidden: RwLock<HashSet<String>>,
    removals: std::sync::atomic::AtomicU64,
}

fn is_hidden_song(hidden: &HashSet<String>, ids: [&str; 3]) -> bool {
    ids.into_iter().any(|id| hidden.contains(id))
}

impl LibraryStore {
    pub fn new(base_app_support_dir: Option<PathBuf>) -> Self {
        Self {
            root_dir: base_app_support_dir.map(|d| d.join("library-cache")),
            db: RwLock::new(None),
            progress: RwLock::new(LibrarySyncProgress::default()),
            edited_pages: RwLock::default(),
            hidden: RwLock::default(),
            removals: Default::default(),
        }
    }

    pub fn cache_dir(&self) -> Option<&Path> {
        self.root_dir.as_deref()
    }

    pub fn db_path(&self) -> Option<PathBuf> {
        self.root_dir.as_ref().map(|d| d.join("library.db"))
    }

    fn with_db<T>(&self, f: impl FnOnce(&LibraryDb) -> T) -> Option<T> {
        {
            let guard = self.db.read().unwrap_or_else(|e| e.into_inner());
            if let Some(db) = guard.as_ref() {
                return Some(f(db));
            }
        }
        let mut guard = self.db.write().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let opened = LibraryDb::open(self.root_dir.as_deref()).ok()?;
            *guard = Some(opened);
        }
        guard.as_ref().map(f)
    }

    fn with_existing_db<T>(&self, f: impl FnOnce(&LibraryDb) -> T) -> Option<T> {
        {
            let guard = self.db.read().unwrap_or_else(|e| e.into_inner());
            if let Some(db) = guard.as_ref() {
                return Some(f(db));
            }
        }
        let dir = self.root_dir.as_deref()?;
        if !dir.join("library.db").exists() {
            return None;
        }
        self.with_db(f)
    }

    fn read_meta(&self) -> LibrarySyncMeta {
        self.with_existing_db(|db| db.load_sync_meta())
            .flatten()
            .filter(|m| m.version == LIBRARY_STORE_VERSION || m.version == 0)
            .unwrap_or_default()
    }

    fn write_meta(&self, meta: &LibrarySyncMeta) {
        let _ = self.with_db(|db| {
            let _ = db.save_sync_meta(meta);
        });
    }

    fn has_collection(&self, name: &str) -> bool {
        self.with_existing_db(|db| db.has_collection(name))
            .unwrap_or(false)
    }

    fn read_songs(&self) -> Option<Arc<SongList>> {
        self.with_existing_db(|db| db.load_songs()).flatten()
    }

    fn read_albums(&self) -> Option<Vec<LockupItem>> {
        self.with_existing_db(|db| db.load_albums()).flatten()
    }

    fn read_artists(&self) -> Option<Vec<LockupItem>> {
        self.with_existing_db(|db| db.load_artists()).flatten()
    }

    fn read_playlists(&self) -> Option<Vec<LockupItem>> {
        self.with_existing_db(|db| db.load_playlists()).flatten()
    }

    fn read_made_for_you(&self) -> Option<Vec<LockupItem>> {
        self.with_existing_db(|db| db.load_collection_lockups("made_for_you"))
            .flatten()
    }

    fn read_recently_added(&self) -> Option<Vec<LockupItem>> {
        self.with_existing_db(|db| db.load_collection_lockups("recently_added"))
            .flatten()
    }

    fn read_music_videos(&self) -> Option<(Vec<LockupItem>, Vec<TrackItem>)> {
        self.with_existing_db(|db| db.load_music_videos()).flatten()
    }

    pub fn save_daap_container_membership(
        &self,
        container_daap_id: u32,
        tracks: &[ContainerItemInput],
        collaborators: &[PlaylistCollaborator],
    ) {
        if container_daap_id == 0 {
            return;
        }
        let _ = self.with_db(|db| {
            let _ =
                db.save_container_membership(i64::from(container_daap_id), tracks, collaborators);
        });
    }

    pub fn merge_subscribed_playlist_songs(
        &self,
        incoming: HashMap<String, TrackItem>,
        replace_all: bool,
    ) {
        if !replace_all && incoming.is_empty() {
            return;
        }
        let _ = self.with_db(|db| {
            let mut map = if replace_all {
                HashMap::new()
            } else {
                db.load_subscribed_playlist_songs()
            };
            for (key, mut track) in incoming {
                let key = key.trim();
                if key.is_empty() || track.title.trim().is_empty() {
                    continue;
                }
                if let Some(prev) = map.get(key) {
                    if track.artwork_url.is_empty() && !prev.artwork_url.is_empty() {
                        track.artwork_url = prev.artwork_url.clone();
                    }
                    if track.artwork_colors.is_empty() && !prev.artwork_colors.is_empty() {
                        track.artwork_colors = prev.artwork_colors.clone();
                    }
                    if track.artist_name.is_empty() && !prev.artist_name.is_empty() {
                        track.artist_name = prev.artist_name.clone();
                    }
                    if track.album_name.is_empty() && !prev.album_name.is_empty() {
                        track.album_name = prev.album_name.clone();
                    }
                    if track.duration_ms == 0 && prev.duration_ms > 0 {
                        track.duration_ms = prev.duration_ms;
                    }
                }
                map.insert(key.to_owned(), track);
            }
            let _ = db.save_subscribed_playlist_songs(&map);
        });
    }

    pub fn save_daap_pins(&self, pins: &[StoredPin]) {
        let _ = self.with_db(|db| {
            let _ = db.save_pins(pins);
        });
    }

    pub fn daap_pins(&self) -> Vec<StoredPin> {
        self.with_existing_db(|db| db.load_pins())
            .unwrap_or_default()
    }

    pub fn load_from_disk_if_needed(&self) -> bool {
        let Some((has_any, last_sync)) = self.with_existing_db(|db| {
            let meta = db
                .load_sync_meta()
                .filter(|m| m.version == LIBRARY_STORE_VERSION)
                .unwrap_or_default();
            (
                db.has_any_collection(),
                meta.last_full_sync_unix.max(meta.last_probe_unix),
            )
        }) else {
            return false;
        };
        if last_sync > 0 {
            let mut progress = self.progress.write().unwrap_or_else(|e| e.into_inner());
            progress.last_sync_unix = progress.last_sync_unix.max(last_sync);
        }
        has_any
    }

    pub fn progress(&self) -> LibrarySyncProgress {
        self.progress
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Top ids of the saved Recently Added list, the baseline an add is detected against.
    pub fn recent_top_ids(&self) -> Vec<String> {
        self.read_recently_added()
            .into_iter()
            .flatten()
            .take(RECENTLY_ADDED_PROBE_LIMIT)
            .map(|item| item.id)
            .collect()
    }

    pub fn set_progress(&self, progress: LibrarySyncProgress) {
        let mut guard = self.progress.write().unwrap_or_else(|e| e.into_inner());
        *guard = progress;
    }

    pub fn collections_needing_sync(
        &self,
        probe: &LibraryProbeSnapshot,
        lang: &str,
        now_unix: u64,
        force_full: bool,
    ) -> Vec<LibraryCollection> {
        let meta = self.read_meta();
        if force_full
            || meta.version != LIBRARY_STORE_VERSION
            || meta.lang != lang
            || meta.last_full_sync_unix == 0
            || now_unix.saturating_sub(meta.last_full_sync_unix) >= FULL_RECONCILE_TTL_SECS
        {
            return LibraryCollection::ALL.to_vec();
        }

        let mut needed = [false; 7];
        let mut mark = |c: LibraryCollection| {
            let idx = match c {
                LibraryCollection::Playlists => 0,
                LibraryCollection::MadeForYou => 1,
                LibraryCollection::RecentlyAdded => 2,
                LibraryCollection::Albums => 3,
                LibraryCollection::Artists => 4,
                LibraryCollection::Songs => 5,
                LibraryCollection::MusicVideos => 6,
            };
            needed[idx] = true;
        };

        if !self.has_collection("playlists") {
            mark(LibraryCollection::Playlists);
        }
        if !self.has_collection("made_for_you") {
            mark(LibraryCollection::MadeForYou);
        }
        if !self.has_collection("recently_added") {
            mark(LibraryCollection::RecentlyAdded);
        }
        if !self.has_collection("albums") {
            mark(LibraryCollection::Albums);
        }
        if !self.has_collection("artists") {
            mark(LibraryCollection::Artists);
        }
        if !self.has_collection("songs") {
            mark(LibraryCollection::Songs);
        }
        if !self.has_collection("music_videos") {
            mark(LibraryCollection::MusicVideos);
        }

        if probe.playlist_fingerprints != meta.playlist_fingerprints {
            mark(LibraryCollection::Playlists);
            mark(LibraryCollection::MadeForYou);
        }

        // Top recently-added catches simultaneous delete+add swaps where meta.total stays unchanged.
        if probe.recent_top_ids != meta.recent_top_ids {
            mark(LibraryCollection::RecentlyAdded);
            mark(LibraryCollection::Albums);
            mark(LibraryCollection::Artists);
            mark(LibraryCollection::Songs);
        }

        if probe.songs_total.is_some() && probe.songs_total != meta.songs_total {
            mark(LibraryCollection::Songs);
            mark(LibraryCollection::RecentlyAdded);
        }
        if probe.albums_total.is_some() && probe.albums_total != meta.albums_total {
            mark(LibraryCollection::Albums);
            mark(LibraryCollection::RecentlyAdded);
        }
        if probe.artists_total.is_some() && probe.artists_total != meta.artists_total {
            mark(LibraryCollection::Artists);
        }
        if probe.music_videos_total.is_some() && probe.music_videos_total != meta.music_videos_total
        {
            mark(LibraryCollection::MusicVideos);
        }

        LibraryCollection::ALL
            .into_iter()
            .enumerate()
            .filter_map(|(i, c)| needed[i].then_some(c))
            .collect()
    }

    pub fn record_probe_commit(
        &self,
        probe: &LibraryProbeSnapshot,
        lang: &str,
        now_unix: u64,
        full_sync_completed: bool,
    ) {
        let mut meta = self.read_meta();
        meta.version = LIBRARY_STORE_VERSION;
        meta.lang = lang.to_owned();
        meta.last_probe_unix = now_unix;
        if full_sync_completed || meta.last_full_sync_unix == 0 {
            meta.last_full_sync_unix = now_unix;
        }
        if probe.songs_total.is_some() {
            meta.songs_total = probe.songs_total;
        }
        if probe.albums_total.is_some() {
            meta.albums_total = probe.albums_total;
        }
        if probe.artists_total.is_some() {
            meta.artists_total = probe.artists_total;
        }
        if probe.music_videos_total.is_some() {
            meta.music_videos_total = probe.music_videos_total;
        }
        meta.recent_top_ids = probe.recent_top_ids.clone();
        meta.playlist_fingerprints = probe.playlist_fingerprints.clone();
        self.write_meta(&meta);
    }

    pub fn daap_revision(&self) -> Option<u32> {
        self.read_meta().daap_revision
    }

    pub fn daap_item_id_map_is_empty(&self) -> bool {
        self.read_meta().daap_item_id_map.is_empty()
    }

    /// The DAAP `miid` of the one library song with this library or catalog ID.
    /// A library ID match wins, since two library songs can share a catalog ID.
    pub fn daap_id_for_song(&self, id: &str) -> Option<u32> {
        self.with_existing_db(|db| db.daap_id_of_song(id))?
            .unwrap_or_else(|err| {
                eprintln!("[amuseic-library] could not look up the DAAP ID of {id}: {err}");
                None
            })
    }

    /// Resolves a track, catalog, or album reference ID into known DAAP `miid` values
    /// using the persisted `daap_item_id_map` and cached `songs` + `music_videos`.
    pub fn find_daap_ids_for_ref(&self, id: &str) -> Vec<u32> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let meta = self.read_meta();
        let music_videos = self.read_music_videos();
        let mut matched_track_ids = HashSet::new();
        matched_track_ids.insert(trimmed.to_owned());

        let mut out = Vec::new();
        if let Some(rest) = trimmed.strip_prefix("daap.")
            && let Ok(parsed) = rest.parse::<u32>()
            && parsed > 0
        {
            out.push(parsed);
        }

        let mut add_match = |id: &str, catalog_id: &str| {
            if !id.is_empty() {
                matched_track_ids.insert(id.to_owned());
                if let Some(rest) = id.strip_prefix("daap.")
                    && let Ok(parsed) = rest.parse::<u32>()
                    && parsed > 0
                {
                    out.push(parsed);
                }
            }
            if !catalog_id.is_empty() {
                matched_track_ids.insert(catalog_id.to_owned());
            }
        };

        for song in self.songs_for_ref(trimmed) {
            add_match(&song.id, &song.catalog_id);
        }
        for t in music_videos.iter().flat_map(|(_, tracks)| tracks) {
            if t.id == trimmed || t.catalog_id == trimmed || track_album_key(t) == trimmed {
                add_match(&t.id, &t.catalog_id);
            }
        }

        let playlist_only_songs = self
            .with_db(|db| db.load_playlist_only_songs())
            .unwrap_or_default();
        for (&daap_id, t) in &playlist_only_songs {
            if t.id == trimmed || t.catalog_id == trimmed {
                out.push(daap_id);
            }
        }
        for (&daap_id, track_id) in &meta.daap_item_id_map {
            if daap_id > 0 && matched_track_ids.contains(track_id) {
                out.push(daap_id);
            }
        }

        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether the library has the song, the music video or every song of the album with this catalog ID.
    pub fn has_catalog_item(&self, catalog_id: i64) -> bool {
        // Items without a catalog ID are saved with 0.
        catalog_id > 0
            && self
                .with_existing_db(|db| db.has_catalog_item(catalog_id))
                .unwrap_or(Ok(false))
                .unwrap_or_else(|err| {
                    eprintln!(
                        "[amuseic-library] could not look up catalog item {catalog_id}: {err}"
                    );
                    false
                })
    }

    /// The library IDs of the albums with this catalog ID. The library can split one into several.
    pub fn library_ids_of_album(&self, catalog_id: &str) -> Vec<String> {
        // Albums without a catalog ID are saved with 0.
        let Some(catalog_id) = catalog_id.parse().ok().filter(|&id: &i64| id > 0) else {
            return Vec::new();
        };
        self.with_existing_db(|db| db.library_ids_of_album(catalog_id))
            .unwrap_or(Ok(Vec::new()))
            .unwrap_or_else(|err| {
                eprintln!("[amuseic-library] could not look up album {catalog_id}: {err}");
                Vec::new()
            })
    }

    /// The songs that a playlist holds and the library does not, by id.
    pub fn playlist_only_songs(&self) -> HashMap<String, TrackItem> {
        self.with_db(|db| db.load_playlist_only_songs())
            .unwrap_or_default()
            .into_values()
            .map(|t| (t.id.clone(), t))
            .collect()
    }

    /// Returns true if the cached songs list contains legacy synthetic `daap.*` IDs
    /// that AMP API endpoints reject and must be re-synced from AMP.
    pub fn songs_have_synthetic_daap_ids(&self) -> bool {
        self.read_songs()
            .is_some_and(|songs| songs.iter().any(|t| t.id().starts_with("daap.")))
    }

    /// Whether the last full sync was made by a version that did not store song tags
    /// or which songs have saved lyrics.
    pub fn song_tags_need_heal(&self) -> bool {
        self.read_meta().daap_item_schema_version < DAAP_ITEM_SCHEMA_VERSION
    }

    /// The stored tags of these songs, by DAAP ID, as saved by [`Self::save_song_tags`].
    pub fn song_tags<T: DeserializeOwned>(&self, daap_ids: &[u32]) -> HashMap<u32, T> {
        let rows = match self.with_existing_db(|db| db.load_song_tags(daap_ids)) {
            Some(Ok(rows)) => rows,
            Some(Err(err)) => {
                eprintln!("[amuseic-library] could not read song tags: {err}");
                return HashMap::new();
            }
            None => return HashMap::new(),
        };
        rows.into_iter()
            .filter_map(|(daap_id, json)| Some((daap_id, serde_json::from_str(&json).ok()?)))
            .collect()
    }

    /// Stores the tags of songs by DAAP ID and drops those of `removed`. With `replace_all`,
    /// `tags` are the whole library.
    pub fn save_song_tags<'a, T: Serialize + 'a>(
        &self,
        tags: impl IntoIterator<Item = (u32, &'a T)>,
        removed: &[u32],
        replace_all: bool,
    ) {
        let rows: Result<Vec<_>, _> = tags
            .into_iter()
            .map(|(daap_id, tags)| Ok((daap_id, serde_json::to_string(tags)?)))
            .collect();
        let saved = rows
            .map_err(|err: serde_json::Error| err.to_string())
            .and_then(|rows| {
                self.with_db(|db| db.save_song_tags(&rows, removed, replace_all))
                    .unwrap_or(Ok(()))
                    .map_err(|err| err.to_string())
            });
        if let Err(err) = saved {
            eprintln!("[amuseic-library] could not store song tags: {err}");
        }
    }

    /// The lyrics the user saved with a song, or `None` when there are none.
    pub fn song_lyrics(&self, daap_id: u32) -> Option<StoredLyrics> {
        self.with_existing_db(|db| db.load_song_lyrics(daap_id))?
            .unwrap_or_else(|err| {
                eprintln!("[amuseic-library] could not read the lyrics of {daap_id}: {err}");
                None
            })
            .map(|(token, text)| StoredLyrics { token, text })
    }

    /// Takes the lyrics tokens of synced songs by DAAP ID, empty for a song without saved
    /// lyrics, and drops the lyrics of `removed`. With `replace_all`, `tokens` are the whole
    /// library.
    pub fn save_lyrics_tokens(&self, tokens: &[(u32, &str)], removed: &[u32], replace_all: bool) {
        if let Some(Err(err)) =
            self.with_db(|db| db.save_lyrics_tokens(tokens, removed, replace_all))
        {
            eprintln!("[amuseic-library] could not store lyrics tokens: {err}");
        }
    }

    /// Stores the text behind a token of [`Self::song_lyrics`]. For lyrics that were just
    /// edited the token is empty until the next sync. Empty text means no saved lyrics.
    pub fn save_song_lyrics(&self, daap_id: u32, token: &str, text: &str) {
        if let Some(Err(err)) = self.with_db(|db| db.save_song_lyrics(daap_id, token, text)) {
            eprintln!("[amuseic-library] could not store the lyrics of {daap_id}: {err}");
        }
    }

    /// Returns true if cached playlists contain legacy unnamed DAAP containers,
    /// dropped curated `pl.*` playlists, or folder / favorite-songs entries
    /// missing required sidebar metadata.
    pub fn playlists_need_heal(&self) -> bool {
        fn item_needs_heal(item: &LockupItem) -> bool {
            if item.title.trim().is_empty() {
                return true;
            }
            if item.kind == "library-playlist-folders" && !item.is_folder {
                return true;
            }
            if !item.is_folder
                && !item.is_favorite_songs
                && matches!(
                    item.title.trim().to_ascii_lowercase().as_str(),
                    "favorite songs" | "favourite songs"
                )
            {
                return true;
            }
            item.children.iter().any(item_needs_heal)
        }
        let meta = self.read_meta();
        if meta.daap_revision.is_some()
            && meta.daap_container_schema_version < DAAP_CONTAINER_SCHEMA_VERSION
        {
            return true;
        }
        let Some(items) = self.read_playlists() else {
            return false;
        };
        if items.iter().any(item_needs_heal) {
            return true;
        }
        // Recover curated `pl.*` playlists that were recorded in `daap_container_id_map`
        // but previously dropped when DAAP returned them with empty titles.
        meta.daap_container_id_map
            .values()
            .any(|id| id.starts_with("pl.") && find_playlist_recursive(&items, id).is_none())
    }

    pub fn has_all_cached_collections(&self, lang: &str) -> bool {
        let meta = self.read_meta();
        meta.version == LIBRARY_STORE_VERSION
            && meta.lang == lang
            && self.has_collection("playlists")
            && self.has_collection("made_for_you")
            && self.has_collection("recently_added")
            && self.has_collection("albums")
            && self.has_collection("artists")
            && self.has_collection("songs")
            && self.has_collection("music_videos")
    }

    pub fn missing_collections(&self) -> Vec<LibraryCollection> {
        let mut out = Vec::new();
        if !self.has_collection("playlists") {
            out.push(LibraryCollection::Playlists);
        }
        if !self.has_collection("made_for_you") {
            out.push(LibraryCollection::MadeForYou);
        }
        if !self.has_collection("recently_added") {
            out.push(LibraryCollection::RecentlyAdded);
        }
        if !self.has_collection("albums") {
            out.push(LibraryCollection::Albums);
        }
        if !self.has_collection("artists") {
            out.push(LibraryCollection::Artists);
        }
        if !self.has_collection("songs") {
            out.push(LibraryCollection::Songs);
        }
        if !self.has_collection("music_videos") {
            out.push(LibraryCollection::MusicVideos);
        }
        out
    }

    pub fn record_daap_commit(
        &self,
        daap_revision: u32,
        id_map: Option<HashMap<u32, String>>,
        container_id_map: Option<HashMap<u32, String>>,
        lang: &str,
        now_unix: u64,
        full_sync_completed: bool,
    ) {
        let mut meta = self.read_meta();
        meta.version = LIBRARY_STORE_VERSION;
        meta.lang = lang.to_owned();
        meta.last_probe_unix = now_unix;
        if full_sync_completed || meta.last_full_sync_unix == 0 {
            meta.last_full_sync_unix = now_unix;
        }
        if full_sync_completed {
            meta.daap_item_schema_version = DAAP_ITEM_SCHEMA_VERSION;
        }
        meta.daap_revision = Some(daap_revision);
        if let Some(map) = id_map {
            meta.daap_item_id_map = map;
        }
        if let Some(cmap) = container_id_map {
            meta.daap_container_id_map = cmap;
            meta.daap_container_schema_version = DAAP_CONTAINER_SCHEMA_VERSION;
        } else if full_sync_completed {
            meta.daap_container_schema_version = DAAP_CONTAINER_SCHEMA_VERSION;
        }
        if let Some(songs) = self.read_songs() {
            meta.songs_total = Some(songs.len() as u64);
        }
        if let Some(albums) = self.read_albums() {
            meta.albums_total = Some(albums.len() as u64);
        }
        if let Some(artists) = self.read_artists() {
            meta.artists_total = Some(artists.len() as u64);
        }
        if let Some((_, mvs)) = self.read_music_videos() {
            meta.music_videos_total = Some(mvs.len() as u64);
        }
        self.write_meta(&meta);
    }

    /// Updates the songs that are in a playlist but not in the library. `removed_daap_ids` are the
    /// songs deleted, or added to the library, since the last sync.
    pub fn apply_daap_playlist_only_sync(
        &self,
        incoming: HashMap<u32, TrackItem>,
        removed_daap_ids: impl IntoIterator<Item = u32>,
        is_full_snapshot: bool,
    ) {
        let _ = self.with_db(|db| {
            let mut songs = if is_full_snapshot {
                HashMap::new()
            } else {
                db.load_playlist_only_songs()
            };
            for daap_id in removed_daap_ids {
                songs.remove(&daap_id);
            }
            songs.extend(incoming);
            let _ = db.save_playlist_only_songs(&songs);
        });
    }

    pub fn apply_daap_songs_sync(
        &self,
        incoming: Vec<(u32, TrackItem)>,
        deleted_daap_ids: &[u32],
        is_full_snapshot: bool,
    ) -> (Arc<SongList>, HashMap<u32, String>) {
        let (existing_songs, existing_albums, mut id_map) = (
            self.read_songs().unwrap_or_default(),
            self.read_albums().unwrap_or_default(),
            self.read_meta().daap_item_id_map,
        );

        let mut prev_by_id: HashMap<&str, Song> = HashMap::new();
        let mut prev_by_cat: HashMap<&str, Song> = HashMap::new();
        for song in existing_songs.iter() {
            if !song.id().is_empty() {
                prev_by_id.insert(song.id(), song);
            }
            if !song.catalog_id().is_empty() {
                prev_by_cat.insert(song.catalog_id(), song);
            }
        }

        let mut album_art_by_id: HashMap<String, String> = HashMap::new();
        let mut album_art_by_title: HashMap<String, String> = HashMap::new();
        for a in &existing_albums {
            if !a.artwork_url.is_empty() {
                if !a.id.is_empty() {
                    album_art_by_id.insert(a.id.clone(), a.artwork_url.clone());
                }
                let key = a.title.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    album_art_by_title
                        .entry(key)
                        .or_insert_with(|| a.artwork_url.clone());
                }
            }
        }

        let enrich = |mut track: TrackItem| -> TrackItem {
            let prev = prev_by_id.get(track.id.as_str()).or_else(|| {
                (!track.catalog_id.is_empty())
                    .then(|| prev_by_cat.get(track.catalog_id.as_str()))
                    .flatten()
            });
            if let Some(prev) = prev {
                let prev = prev.to_track();
                if track.artwork_url.is_empty() {
                    track.artwork_url = prev.artwork_url;
                }
                if track.artwork_colors.is_empty() {
                    track.artwork_colors = prev.artwork_colors;
                }
                if track.artist_id.is_empty() {
                    track.artist_id = prev.artist_id;
                }
                if track.artists.is_empty() {
                    track.artists = prev.artists;
                }
                if track.album_id.is_empty() {
                    track.album_id = prev.album_id;
                }
                if track.preview_url.is_empty() {
                    track.preview_url = prev.preview_url;
                }
                if track.share_url.is_empty() {
                    track.share_url = prev.share_url;
                }
                if track.date_added_unix == 0 {
                    track.date_added_unix = prev.date_added_unix;
                }
            }
            if track.artwork_url.is_empty() {
                if !track.album_id.is_empty()
                    && let Some(url) = album_art_by_id.get(&track.album_id)
                {
                    track.artwork_url = url.clone();
                } else {
                    let key = track.album_name.trim().to_ascii_lowercase();
                    if let Some(url) = album_art_by_title.get(&key) {
                        track.artwork_url = url.clone();
                    }
                }
            }
            track
        };

        let mut merged = SongListBuilder::default();
        if is_full_snapshot {
            id_map.clear();
            for (daap_id, track) in incoming {
                let track = enrich(track);
                if daap_id > 0 && !track.id.is_empty() {
                    id_map.insert(daap_id, track.id.clone());
                }
                merged.push(&track);
            }
        } else {
            let mut deleted_track_ids = HashSet::new();
            for daap_id in deleted_daap_ids {
                if let Some(tid) = id_map.remove(daap_id) {
                    deleted_track_ids.insert(tid);
                }
                deleted_track_ids.insert(format!("daap.{daap_id}"));
            }
            let mut changed: Vec<(u32, TrackItem)> = Vec::new();
            let mut changed_pos: HashMap<String, usize> = HashMap::new();
            for (daap_id, track) in incoming {
                let track = enrich(track);
                if daap_id > 0 && !track.id.is_empty() {
                    id_map.insert(daap_id, track.id.clone());
                }
                if let Some(&idx) = changed_pos.get(&track.id) {
                    changed[idx] = (daap_id, track);
                } else {
                    changed_pos.insert(track.id.clone(), changed.len());
                    changed.push((daap_id, track));
                }
            }
            // A song added again has a new DAAP ID, and Apple may reuse the old one.
            id_map.retain(|daap_id, id| {
                changed_pos
                    .get(id)
                    .is_none_or(|&idx| changed[idx].0 == *daap_id)
            });
            let mut replaced = HashSet::new();
            for song in existing_songs.iter() {
                if deleted_track_ids.contains(song.id()) {
                    continue;
                }
                if let Some(&idx) = changed_pos.get(song.id()) {
                    merged.push(&changed[idx].1);
                    replaced.insert(idx);
                } else {
                    merged.push(&song.to_track());
                }
            }
            for (idx, (_, track)) in changed.iter().enumerate() {
                if !replaced.contains(&idx) {
                    merged.push(track);
                }
            }
            let mut meta = self.read_meta();
            meta.daap_item_id_map = id_map.clone();
            let _ = self.with_db(|db| {
                let _ = db.change_songs(&deleted_track_ids, &changed);
                let _ = db.save_sync_meta(&meta);
            });
            return (Arc::new(merged.finish()), id_map);
        }

        let shared = Arc::new(merged.finish());
        self.save_songs_shared_with_map(Arc::clone(&shared), &id_map);
        (shared, id_map)
    }

    pub fn apply_daap_music_videos_sync(
        &self,
        incoming: Vec<(u32, TrackItem)>,
        deleted_daap_ids: &[u32],
        is_full_snapshot: bool,
        id_map: &mut HashMap<u32, String>,
    ) {
        let existing_tracks = self
            .read_music_videos()
            .map(|(_, tracks)| tracks)
            .unwrap_or_default();

        let mut prev_by_id: HashMap<String, &TrackItem> = HashMap::new();
        let mut prev_by_cat: HashMap<String, &TrackItem> = HashMap::new();
        for t in &existing_tracks {
            if !t.id.is_empty() {
                prev_by_id.insert(t.id.clone(), t);
            }
            if !t.catalog_id.is_empty() {
                prev_by_cat.insert(t.catalog_id.clone(), t);
            }
        }

        let enrich = |mut track: TrackItem| -> TrackItem {
            let prev = prev_by_id.get(&track.id).copied().or_else(|| {
                (!track.catalog_id.is_empty())
                    .then(|| prev_by_cat.get(&track.catalog_id).copied())
                    .flatten()
            });
            if let Some(p) = prev {
                if track.artwork_url.is_empty() && !p.artwork_url.is_empty() {
                    track.artwork_url = p.artwork_url.clone();
                }
                if track.artwork_colors.is_empty() && !p.artwork_colors.is_empty() {
                    track.artwork_colors = p.artwork_colors.clone();
                }
                if track.artist_id.is_empty() && !p.artist_id.is_empty() {
                    track.artist_id = p.artist_id.clone();
                }
                if track.album_id.is_empty() && !p.album_id.is_empty() {
                    track.album_id = p.album_id.clone();
                }
                if track.preview_url.is_empty() && !p.preview_url.is_empty() {
                    track.preview_url = p.preview_url.clone();
                }
                if track.share_url.is_empty() && !p.share_url.is_empty() {
                    track.share_url = p.share_url.clone();
                }
                if track.date_added_unix == 0 && p.date_added_unix > 0 {
                    track.date_added_unix = p.date_added_unix;
                }
            }
            track
        };

        let merged_tracks: Vec<TrackItem> = if is_full_snapshot {
            let mut out = Vec::with_capacity(incoming.len());
            for (daap_id, track) in incoming {
                let track = enrich(track);
                if daap_id > 0 && !track.id.is_empty() {
                    id_map.insert(daap_id, track.id.clone());
                }
                out.push(track);
            }
            out
        } else {
            let mut deleted_ids = HashSet::new();
            for daap_id in deleted_daap_ids {
                if let Some(tid) = id_map.remove(daap_id) {
                    deleted_ids.insert(tid);
                }
                deleted_ids.insert(format!("daap.{daap_id}"));
            }
            let mut out: Vec<TrackItem> = existing_tracks
                .iter()
                .filter(|t| !deleted_ids.contains(&t.id))
                .cloned()
                .collect();
            let mut pos_by_id: HashMap<String, usize> = out
                .iter()
                .enumerate()
                .map(|(i, t)| (t.id.clone(), i))
                .collect();
            for (daap_id, track) in incoming {
                let track = enrich(track);
                if daap_id > 0 && !track.id.is_empty() {
                    id_map.insert(daap_id, track.id.clone());
                }
                if let Some(&idx) = pos_by_id.get(&track.id) {
                    out[idx] = track;
                } else {
                    pos_by_id.insert(track.id.clone(), out.len());
                    out.push(track);
                }
            }
            out
        };

        let items: Vec<LockupItem> = merged_tracks
            .iter()
            .map(|t| {
                let target_id = if !t.catalog_id.is_empty() {
                    t.catalog_id.as_str()
                } else {
                    t.id.as_str()
                };
                LockupItem {
                    id: t.id.clone(),
                    kind: "library-music-videos".into(),
                    title: t.title.clone(),
                    subtitle: t.artist_name.clone(),
                    artwork_url: t.artwork_url.clone(),
                    route_path: format!("/music-video/{target_id}"),
                    is_explicit: t.is_explicit,
                    aspect_ratio: "wide".into(),
                    catalog_id: t.catalog_id.clone(),
                    in_library: true,
                    share_url: t.share_url.clone(),
                    date_added_unix: t.date_added_unix,
                    ..Default::default()
                }
            })
            .collect();

        self.save_music_videos_with_map(items, merged_tracks, id_map);
    }

    pub fn apply_daap_containers_sync(
        &self,
        incoming: Vec<(u32, u32, LockupItem)>,
        deleted_daap_ids: &[u32],
        is_full_snapshot: bool,
    ) -> (Vec<LockupItem>, HashMap<u32, String>) {
        let (existing_playlists, mut container_id_map) = (
            self.read_playlists().unwrap_or_default(),
            self.read_meta().daap_container_id_map,
        );

        let mut prev_by_id: HashMap<String, &LockupItem> = HashMap::new();
        let mut prev_by_cat: HashMap<String, &LockupItem> = HashMap::new();
        let mut prev_by_title: HashMap<String, &LockupItem> = HashMap::new();
        fn index_prev<'a>(
            items: &'a [LockupItem],
            by_id: &mut HashMap<String, &'a LockupItem>,
            by_cat: &mut HashMap<String, &'a LockupItem>,
            by_title: &mut HashMap<String, &'a LockupItem>,
        ) {
            for p in items {
                if !p.id.is_empty() {
                    by_id.insert(p.id.clone(), p);
                }
                if !p.catalog_id.is_empty() {
                    by_cat.insert(p.catalog_id.clone(), p);
                }
                let key = p.title.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    by_title.entry(key).or_insert(p);
                }
                if !p.children.is_empty() {
                    index_prev(&p.children, by_id, by_cat, by_title);
                }
            }
        }
        index_prev(
            &existing_playlists,
            &mut prev_by_id,
            &mut prev_by_cat,
            &mut prev_by_title,
        );

        let enrich = |mut item: LockupItem, preserve_children: bool| -> LockupItem {
            let prev = prev_by_id
                .get(&item.id)
                .copied()
                .or_else(|| {
                    (!item.catalog_id.is_empty())
                        .then(|| prev_by_cat.get(&item.catalog_id).copied())
                        .flatten()
                })
                .or_else(|| {
                    let key = item.title.trim().to_ascii_lowercase();
                    (!key.is_empty())
                        .then(|| prev_by_title.get(&key).copied())
                        .flatten()
                });
            if let Some(p) = prev {
                if item.title.trim().is_empty() && !p.title.trim().is_empty() {
                    item.title = p.title.clone();
                }
                if item.description.is_empty() && !p.description.is_empty() {
                    item.description = p.description.clone();
                }
                let same_or_missing_art =
                    item.artwork_url.is_empty() || item.artwork_url == p.artwork_url;
                if item.artwork_url.is_empty() && !p.artwork_url.is_empty() {
                    item.artwork_url = p.artwork_url.clone();
                }
                if item.bg_color.is_empty() && !p.bg_color.is_empty() && same_or_missing_art {
                    item.bg_color = p.bg_color.clone();
                }
                if item.has_collaboration {
                    if !item.is_collaborative_host && p.is_collaborative_host {
                        item.is_collaborative_host = true;
                    }
                    if item.collaboration_invite_url.is_empty()
                        && !p.collaboration_invite_url.is_empty()
                    {
                        item.collaboration_invite_url = p.collaboration_invite_url.clone();
                    }
                    if item.collaboration_invite_type == 0 && p.collaboration_invite_type > 0 {
                        item.collaboration_invite_type = p.collaboration_invite_type;
                    }
                    if item.collaboration_invite_expiration == 0
                        && p.collaboration_invite_expiration > 0
                    {
                        item.collaboration_invite_expiration = p.collaboration_invite_expiration;
                    }
                } else {
                    item.is_collaborative_host = false;
                    item.collaboration_invite_url.clear();
                    item.collaboration_invite_type = 0;
                    item.collaboration_invite_expiration = 0;
                }
                if !item.is_public && p.is_public {
                    item.is_public = true;
                }
                if !item.is_folder && p.is_folder {
                    item.is_folder = true;
                    item.kind = "library-playlist-folders".into();
                    item.route_path = format!("/library/playlist-folder/{}", item.id);
                    item.subtitle = "Folder".into();
                    item.can_edit = false;
                }
                if !item.is_favorite_songs && p.is_favorite_songs {
                    item.is_favorite_songs = true;
                    item.can_edit = false;
                }
                let is_curated_id = item.id.starts_with("pl.") && !item.id.starts_with("pl.u-");
                if item.is_folder || item.is_favorite_songs || is_curated_id {
                    item.can_edit = false;
                }
                if item.share_url.is_empty() && !p.share_url.is_empty() {
                    item.share_url = p.share_url.clone();
                }
                if item.subtitle.is_empty() && !p.subtitle.is_empty() {
                    item.subtitle = p.subtitle.clone();
                }
                if preserve_children && item.children.is_empty() && !p.children.is_empty() {
                    item.children = p.children.clone();
                }
                if item.catalog_id.is_empty() && !p.catalog_id.is_empty() {
                    item.catalog_id = p.catalog_id.clone();
                }
                if item.date_added_unix == 0 && p.date_added_unix > 0 {
                    item.date_added_unix = p.date_added_unix;
                }
            }
            item
        };

        let merged: Vec<LockupItem> = if is_full_snapshot {
            container_id_map.clear();
            let mut flat: Vec<(u32, u32, LockupItem)> = Vec::with_capacity(incoming.len());
            let mut seen_ids = HashSet::with_capacity(incoming.len());
            for (daap_id, parent_id, item) in incoming {
                let mut item = enrich(item, false);
                item.children.clear();
                if item.title.trim().is_empty() {
                    continue;
                }
                if daap_id > 0 && !item.id.is_empty() {
                    container_id_map.insert(daap_id, item.id.clone());
                }
                if !item.id.is_empty() && !seen_ids.insert(item.id.clone()) {
                    continue;
                }
                flat.push((daap_id, parent_id, item));
            }

            let mut idx_by_daap_id: HashMap<u32, usize> = HashMap::with_capacity(flat.len());
            for (idx, (daap_id, _, _)) in flat.iter().enumerate() {
                if *daap_id > 0 {
                    idx_by_daap_id.entry(*daap_id).or_insert(idx);
                }
            }
            let mut children_by_parent: HashMap<usize, Vec<usize>> = HashMap::new();
            let mut root_indices: Vec<usize> = Vec::new();
            for (idx, (_, parent_id, _)) in flat.iter().enumerate() {
                if *parent_id > 0
                    && let Some(&parent_idx) = idx_by_daap_id.get(parent_id)
                    && parent_idx != idx
                {
                    children_by_parent.entry(parent_idx).or_default().push(idx);
                } else {
                    root_indices.push(idx);
                }
            }
            for &parent_idx in children_by_parent.keys() {
                let folder = &mut flat[parent_idx].2;
                if !folder.is_folder {
                    folder.is_folder = true;
                    folder.kind = "library-playlist-folders".into();
                    folder.route_path = format!("/library/playlist-folder/{}", folder.id);
                    folder.subtitle = "Folder".into();
                    folder.can_edit = false;
                }
            }

            fn build_node(
                idx: usize,
                flat: &[(u32, u32, LockupItem)],
                children_by_parent: &HashMap<usize, Vec<usize>>,
                visiting: &mut HashSet<usize>,
            ) -> LockupItem {
                let mut item = flat[idx].2.clone();
                if visiting.insert(idx) {
                    if let Some(child_indices) = children_by_parent.get(&idx) {
                        for &c_idx in child_indices {
                            if !visiting.contains(&c_idx) {
                                item.children.push(build_node(
                                    c_idx,
                                    flat,
                                    children_by_parent,
                                    visiting,
                                ));
                            }
                        }
                    }
                    visiting.remove(&idx);
                }
                item
            }

            let mut visiting = HashSet::new();
            root_indices
                .into_iter()
                .map(|idx| build_node(idx, &flat, &children_by_parent, &mut visiting))
                .collect()
        } else {
            let mut deleted_ids = HashSet::new();
            for daap_id in deleted_daap_ids {
                if let Some(pid) = container_id_map.remove(daap_id) {
                    deleted_ids.insert(pid);
                }
                deleted_ids.insert(format!("daap.pl.{daap_id}"));
            }

            fn prune_deleted(
                items: &[LockupItem],
                deleted_ids: &HashSet<String>,
            ) -> Vec<LockupItem> {
                items
                    .iter()
                    .filter(|p| !deleted_ids.contains(&p.id) && !p.title.trim().is_empty())
                    .map(|p| {
                        let mut cloned = p.clone();
                        if !cloned.children.is_empty() {
                            cloned.children = prune_deleted(&cloned.children, deleted_ids);
                        }
                        cloned
                    })
                    .collect()
            }
            fn update_in_place(items: &mut [LockupItem], updated: &LockupItem) -> bool {
                for item in items.iter_mut() {
                    if item.id == updated.id {
                        *item = updated.clone();
                        return true;
                    }
                    if !item.children.is_empty() && update_in_place(&mut item.children, updated) {
                        return true;
                    }
                }
                false
            }
            let mut out = prune_deleted(&existing_playlists, &deleted_ids);
            let mut parents = Vec::with_capacity(incoming.len());
            for (daap_id, parent_id, item) in incoming {
                let item = enrich(item, true);
                if item.title.trim().is_empty() {
                    continue;
                }
                if daap_id > 0 && !item.id.is_empty() {
                    container_id_map.insert(daap_id, item.id.clone());
                }
                parents.push((item.id.clone(), parent_id));
                if !update_in_place(&mut out, &item) {
                    out.push(item);
                }
            }
            // Repeated until nothing moves: a folder can only go into one that was inside it
            // after that one has moved out.
            loop {
                let before = parents.len();
                parents.retain(|(id, parent_id)| {
                    let folder_id = match parent_id {
                        0 => Some(PLAYLISTS_ROOT_ID),
                        _ => container_id_map.get(parent_id).map(String::as_str),
                    };
                    folder_id.is_none_or(|to| move_to_folder(&mut out, id, to).is_none())
                });
                if parents.len() == before {
                    break;
                }
            }
            out
        };

        self.save_playlists_with_map(merged.clone(), &container_id_map);
        (merged, container_id_map)
    }

    pub fn ensure_made_for_you_initialized(&self) {
        if !self.has_collection("made_for_you") {
            self.save_made_for_you(Vec::new());
        }
    }

    /// Rebuilds the albums and artists once when an older version built them, from the saved songs
    /// and tags. Returns whether it did.
    pub fn rebuild_outdated_collections(&self) -> bool {
        match self.with_existing_db(|db| db.take_collections_outdated()) {
            Some(Ok(true)) => {}
            Some(Err(err)) => {
                eprintln!(
                    "[amuseic-library] could not check for outdated albums and artists: {err}"
                );
                return false;
            }
            Some(Ok(false)) | None => return false,
        }
        // The rebuild drops what only a sync knows. Empty names make the match go by ID alone.
        let albums: Vec<_> = self
            .read_albums()
            .unwrap_or_default()
            .into_iter()
            .map(|a| {
                let name = String::new();
                (a.id, name, a.is_favorited, a.date_added_unix, a.bg_color)
            })
            .collect();
        let artists: Vec<_> = self
            .read_artists()
            .unwrap_or_default()
            .into_iter()
            .map(|a| (a.id, String::new(), a.is_favorited))
            .collect();
        self.rebuild_daap_derived_collections();
        self.apply_daap_groups_metadata(&albums, &HashMap::new(), &artists);
        self.invalidate_details_of_kind(LibraryDetailKind::Album);
        self.invalidate_details_of_kind(LibraryDetailKind::Artist);
        true
    }

    /// Derives `albums`, `artists`, and `recently_added` locally from cached DAAP
    /// `songs` and `playlists`, preserving any previously cached artwork URLs.
    pub fn rebuild_daap_derived_collections(&self) {
        let (songs, playlists, existing_albums, existing_artists) = (
            self.read_songs().unwrap_or_default(),
            self.read_playlists().unwrap_or_default(),
            self.read_albums().unwrap_or_default(),
            self.read_artists().unwrap_or_default(),
        );

        let album_artists = self.album_artists_by_song();
        let albums = album_lockups(&songs, &existing_albums, &album_artists);
        let artists = artist_lockups(&songs, &existing_artists, &album_artists);

        // Recently Added: combine albums + non-folder playlists sorted by date_added_unix desc
        let mut recent: Vec<LockupItem> = Vec::with_capacity(albums.len() + playlists.len());
        recent.extend(albums.iter().cloned());
        for pl in &playlists {
            if pl.kind != "library-playlist-folders" {
                recent.push(pl.clone());
            }
        }
        sort_recently_added(&mut recent);

        self.save_albums(albums);
        self.save_artists(artists);
        self.save_recently_added(recent);
    }

    /// `album_catalog_ids` are by library album ID.
    pub fn apply_daap_groups_metadata(
        &self,
        albums_meta: &[(String, String, bool, u64, String)],
        album_catalog_ids: &HashMap<String, String>,
        artists_meta: &[(String, String, bool)],
    ) {
        if albums_meta.is_empty() && artists_meta.is_empty() {
            return;
        }
        let mut album_by_id: HashMap<&str, (bool, u64, &str)> = HashMap::new();
        let mut album_by_title: HashMap<String, (bool, u64, &str)> = HashMap::new();
        for (cloud_id, name, is_fav, date_added, bg_color) in albums_meta {
            let bg = bg_color.trim();
            if !cloud_id.trim().is_empty() {
                album_by_id.insert(cloud_id.trim(), (*is_fav, *date_added, bg));
            }
            let key = name.trim().to_ascii_lowercase();
            if !key.is_empty() {
                album_by_title
                    .entry(key)
                    .or_insert((*is_fav, *date_added, bg));
            }
        }
        let mut artist_by_id: HashMap<&str, bool> = HashMap::new();
        let mut artist_by_name: HashMap<String, bool> = HashMap::new();
        for (cloud_id, name, is_fav) in artists_meta {
            if !cloud_id.trim().is_empty() {
                artist_by_id.insert(cloud_id.trim(), *is_fav);
            }
            let key = name.trim().to_ascii_lowercase();
            if !key.is_empty() {
                artist_by_name.entry(key).or_insert(*is_fav);
            }
        }

        let mut albums_to_write = None;
        let mut artists_to_write = None;
        let mut recent_to_write = None;
        if let Some(mut albums) = self.read_albums() {
            let mut changed = false;
            for a in albums.iter_mut() {
                changed |= set_album_catalog_id(a, album_catalog_ids);
                let matched = album_by_id.get(a.id.as_str()).copied().or_else(|| {
                    album_by_title
                        .get(&a.title.trim().to_ascii_lowercase())
                        .copied()
                });
                if let Some((is_fav, date_added, bg_color)) = matched {
                    if is_fav && !a.is_favorited {
                        a.is_favorited = true;
                        changed = true;
                    }
                    if date_added > a.date_added_unix {
                        a.date_added_unix = date_added;
                        changed = true;
                    }
                    if !bg_color.is_empty() && a.bg_color != bg_color {
                        a.bg_color = bg_color.to_owned();
                        changed = true;
                    }
                }
            }
            if changed {
                albums_to_write = Some(albums);
            }
        }
        if let Some(mut artists) = self.read_artists() {
            let mut changed = false;
            for a in artists.iter_mut() {
                let matched = artist_by_id.get(a.id.as_str()).copied().or_else(|| {
                    artist_by_name
                        .get(&a.title.trim().to_ascii_lowercase())
                        .copied()
                });
                if let Some(is_fav) = matched
                    && is_fav
                    && !a.is_favorited
                {
                    a.is_favorited = true;
                    changed = true;
                }
            }
            if changed {
                artists_to_write = Some(artists);
            }
        }
        if let Some(mut recent) = self.read_recently_added() {
            let mut changed = false;
            for item in recent.iter_mut() {
                if item.kind != "library-albums" {
                    continue;
                }
                changed |= set_album_catalog_id(item, album_catalog_ids);
                let matched = album_by_id.get(item.id.as_str()).copied().or_else(|| {
                    album_by_title
                        .get(&item.title.trim().to_ascii_lowercase())
                        .copied()
                });
                if let Some((is_fav, date_added, bg_color)) = matched {
                    if is_fav && !item.is_favorited {
                        item.is_favorited = true;
                        changed = true;
                    }
                    if date_added > item.date_added_unix {
                        item.date_added_unix = date_added;
                        changed = true;
                    }
                    if !bg_color.is_empty() && item.bg_color != bg_color {
                        item.bg_color = bg_color.to_owned();
                        changed = true;
                    }
                }
            }
            if changed {
                recent.sort_by(|a, b| {
                    b.date_added_unix
                        .cmp(&a.date_added_unix)
                        .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                });
                recent_to_write = Some(recent);
            }
        }

        if albums_to_write.is_some() || artists_to_write.is_some() || recent_to_write.is_some() {
            let _ = self.with_db(|db| {
                if let Some(items) = albums_to_write {
                    let _ = db.save_albums(&items);
                }
                if let Some(items) = artists_to_write {
                    let _ = db.save_artists(&items);
                }
                if let Some(items) = recent_to_write {
                    let _ = db.save_collection_lockups("recently_added", &items);
                }
            });
        }
    }

    pub fn local_album_detail(&self, id: &str) -> Option<PageData> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut tracks = self.without_hidden_songs(self.songs_of_album(trimmed));
        if tracks.is_empty() {
            let moved = self.edited_page_now(trimmed, song_album_key)?;
            return self.local_album_detail(&moved);
        }
        tracks.sort_by(|a, b| {
            a.disc_number
                .cmp(&b.disc_number)
                .then_with(|| a.track_number.cmp(&b.track_number))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
        let albums = self.albums_by_ids(&[trimmed.to_owned()].into());
        let cached_album = albums.first();
        let first = tracks.first()?;
        let title = cached_album
            .map(|a| a.title.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !first.album_name.is_empty() {
                    first.album_name.clone()
                } else {
                    first.title.clone()
                }
            });
        let subtitle = cached_album
            .map(|a| a.subtitle.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| first.artist_name.clone());
        let artwork_url = cached_album
            .map(|a| a.artwork_url.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                tracks
                    .iter()
                    .find(|t| !t.artwork_url.is_empty())
                    .map(|t| t.artwork_url.clone())
            })
            .unwrap_or_default();
        let bg_color = cached_album
            .map(|a| a.bg_color.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                tracks
                    .iter()
                    .find_map(|t| t.artwork_colors.first().cloned())
            })
            .unwrap_or_default();
        let is_dark_ambient = is_hex_color_dark(&bg_color);
        let genre = tracks
            .iter()
            .find_map(|t| t.genre_names.first().cloned())
            .unwrap_or_default();
        let artist_id = first.artist_id.clone();
        let artists = first.artists.clone();
        let mut page = PageData {
            title,
            subtitle,
            artist_id,
            artists,
            artwork_url,
            bg_color,
            is_dark_ambient,
            genre,
            resource_id: trimmed.to_owned(),
            resource_kind: "library-albums".into(),
            in_library: true,
            tracks,
            ..Default::default()
        };
        page.keep_album_artist_credits();
        Some(page)
    }

    /// Persists an album's ambient background hex color onto cached album lockups
    /// so subsequent opens render the exact ambient tint synchronously.
    pub fn update_album_bg_color(&self, id: &str, bg_color: &str) {
        let trimmed_id = id.trim();
        let trimmed_bg = bg_color.trim();
        if trimmed_id.is_empty() || trimmed_bg.is_empty() {
            return;
        }
        let ids = HashSet::from([trimmed_id.to_owned()]);
        let mut albums = self.albums_by_ids(&ids);
        albums.retain(|a| a.bg_color != trimmed_bg);
        for album in &mut albums {
            album.bg_color = trimmed_bg.to_owned();
        }
        let mut recent_to_write = None;
        if let Some(mut recent) = self.read_recently_added() {
            let mut changed = false;
            for item in recent.iter_mut() {
                if (item.id == trimmed_id
                    || (!item.catalog_id.is_empty() && item.catalog_id == trimmed_id))
                    && item.bg_color != trimmed_bg
                {
                    item.bg_color = trimmed_bg.to_owned();
                    changed = true;
                }
            }
            if changed {
                recent_to_write = Some(recent);
            }
        }
        if !albums.is_empty() || recent_to_write.is_some() {
            let _ = self.with_db(|db| {
                if !albums.is_empty() {
                    let _ = db.update_albums_and_artists(&ids, &albums, &[]);
                }
                if let Some(items) = recent_to_write {
                    let _ = db.save_collection_lockups("recently_added", &items);
                }
            });
        }
    }

    pub fn update_playlist_bg_color(&self, id: &str, bg_color: &str) {
        let trimmed_id = id.trim();
        let trimmed_bg = bg_color.trim();
        if trimmed_id.is_empty() || trimmed_bg.is_empty() {
            return;
        }
        self.set_playlist_bg_color_inner(trimmed_id, trimmed_bg, false);
    }

    pub fn clear_playlist_bg_color(&self, id: &str) {
        let trimmed_id = id.trim();
        if trimmed_id.is_empty() {
            return;
        }
        self.set_playlist_bg_color_inner(trimmed_id, "", true);
    }

    fn set_playlist_bg_color_inner(
        &self,
        target_id: &str,
        bg_color: &str,
        invalidate_detail: bool,
    ) {
        fn update_tree(items: &mut [LockupItem], target_id: &str, bg_color: &str) -> bool {
            let mut changed = false;
            for item in items.iter_mut() {
                if (item.id == target_id
                    || (!item.catalog_id.is_empty() && item.catalog_id == target_id))
                    && item.bg_color != bg_color
                {
                    item.bg_color = bg_color.to_owned();
                    changed = true;
                }
                if !item.children.is_empty() && update_tree(&mut item.children, target_id, bg_color)
                {
                    changed = true;
                }
            }
            changed
        }

        let mut playlists_to_write = None;
        let mut recent_to_write = None;
        if let Some(mut playlists) = self.read_playlists()
            && update_tree(&mut playlists, target_id, bg_color)
        {
            playlists_to_write = Some(playlists);
        }
        if let Some(mut recent) = self.read_recently_added() {
            let mut changed = false;
            for item in recent.iter_mut() {
                if item.kind == "library-playlists"
                    && (item.id == target_id
                        || (!item.catalog_id.is_empty() && item.catalog_id == target_id))
                    && item.bg_color != bg_color
                {
                    item.bg_color = bg_color.to_owned();
                    changed = true;
                }
            }
            if changed {
                recent_to_write = Some(recent);
            }
        }
        let cmap = if playlists_to_write.is_some() {
            self.read_meta().daap_container_id_map
        } else {
            HashMap::new()
        };
        if playlists_to_write.is_some() || recent_to_write.is_some() || !invalidate_detail {
            let is_dark = is_hex_color_dark(bg_color);
            let _ = self.with_existing_db(|db| {
                if let Some(items) = playlists_to_write {
                    let _ = db.save_playlists(&items, &cmap);
                }
                if let Some(items) = recent_to_write {
                    let _ = db.save_collection_lockups("recently_added", &items);
                }
                if !invalidate_detail {
                    let _ = db.update_playlist_detail_bg_color(
                        target_id,
                        bg_color,
                        is_dark,
                        DETAIL_STORE_VERSION,
                    );
                }
            });
        }
        if invalidate_detail {
            self.invalidate_detail(LibraryDetailKind::Playlist, target_id);
        }
    }

    pub fn albums_missing_daap_artwork(&self) -> Vec<(String, u32, String)> {
        let (Some(albums), Some(songs)) = (self.read_albums(), self.read_songs()) else {
            return Vec::new();
        };
        let mut missing_ids: HashSet<&str> = albums
            .iter()
            .filter(|a| lacks_artwork(a))
            .map(|a| a.id.as_str())
            .collect();
        if missing_ids.is_empty() {
            return Vec::new();
        }
        let meta = self.read_meta();
        let mut daap_id_by_track_id: HashMap<&str, u32> =
            HashMap::with_capacity(meta.daap_item_id_map.len());
        for (&daap_id, track_id) in &meta.daap_item_id_map {
            if daap_id > 0 && !track_id.is_empty() {
                daap_id_by_track_id
                    .entry(track_id.as_str())
                    .or_insert(daap_id);
            }
        }
        let mut out = Vec::with_capacity(missing_ids.len());
        // Prefer available tracks so partially-delisted albums don't pick a delisted representative.
        for want_unavailable in [false, true] {
            for t in songs.iter() {
                if missing_ids.is_empty() {
                    break;
                }
                if t.is_unavailable() != want_unavailable {
                    continue;
                }
                let key = song_album_key(t);
                let matched_id = if !t.album_id().is_empty() && missing_ids.contains(t.album_id()) {
                    Some(t.album_id().to_owned())
                } else if missing_ids.contains(key.as_ref()) {
                    Some(key.into_owned())
                } else {
                    None
                };
                let Some(alb_id) = matched_id else {
                    continue;
                };
                let daap_id = daap_id_by_track_id
                    .get(t.id())
                    .copied()
                    .or_else(|| {
                        t.id()
                            .strip_prefix("daap.")
                            .and_then(|s| s.parse::<u32>().ok())
                    })
                    .unwrap_or(0);
                let cloud_album_id =
                    if !t.album_id().is_empty() && !t.album_id().starts_with("daap-alb.") {
                        t.album_id().to_owned()
                    } else if !alb_id.starts_with("daap-alb.") {
                        alb_id.clone()
                    } else {
                        String::new()
                    };
                if daap_id > 0 || !cloud_album_id.is_empty() {
                    missing_ids.remove(alb_id.as_str());
                    out.push((alb_id, daap_id, cloud_album_id));
                }
            }
        }
        out
    }

    pub fn apply_daap_hydrated_artworks(
        &self,
        updates: &HashMap<String, (String, String)>,
    ) -> bool {
        if updates.is_empty() {
            return false;
        }
        let mut songs_to_write = None;
        let mut albums_to_write = None;
        let mut artists_to_write = None;
        let mut recent_to_write = None;
        let id_map = self.read_meta().daap_item_id_map;
        {
            let mut daap_id_by_track_id: HashMap<String, u32> =
                HashMap::with_capacity(id_map.len());
            for (&daap_id, track_id) in &id_map {
                if daap_id > 0 && !track_id.is_empty() {
                    daap_id_by_track_id
                        .entry(track_id.clone())
                        .or_insert(daap_id);
                }
            }

            let mut album_art_map: HashMap<String, (String, String)> = HashMap::new();
            for (k, (art, bg)) in updates {
                if !art.is_empty() || !bg.is_empty() {
                    album_art_map.insert(k.clone(), (art.clone(), bg.clone()));
                }
            }

            let resolve_song_update = |t: Song<'_>| -> Option<&(String, String)> {
                let daap_id = daap_id_by_track_id
                    .get(t.id())
                    .copied()
                    .or_else(|| {
                        t.id()
                            .strip_prefix("daap.")
                            .and_then(|s| s.parse::<u32>().ok())
                    })
                    .unwrap_or(0);
                if daap_id > 0
                    && let Some(hit) = updates.get(&daap_id.to_string())
                {
                    return Some(hit);
                }
                if !t.album_id().is_empty()
                    && let Some(hit) = updates.get(t.album_id())
                {
                    return Some(hit);
                }
                None
            };

            let mut artist_art_map: HashMap<String, String> = HashMap::new();
            if let Some(songs) = self.read_songs() {
                for t in songs.iter() {
                    if let Some((art, bg)) = resolve_song_update(t)
                        && (!art.is_empty() || !bg.is_empty())
                    {
                        let key = song_album_key(t).into_owned();
                        album_art_map
                            .entry(key)
                            .or_insert_with(|| (art.clone(), bg.clone()));
                        if !t.album_id().is_empty() {
                            album_art_map
                                .entry(t.album_id().to_owned())
                                .or_insert_with(|| (art.clone(), bg.clone()));
                        }
                    }
                }

                let mut songs_changed = false;
                for t in songs.iter() {
                    let hit = resolve_song_update(t)
                        .or_else(|| {
                            (!t.album_id().is_empty())
                                .then(|| album_art_map.get(t.album_id()))
                                .flatten()
                        })
                        .or_else(|| album_art_map.get(song_album_key(t).as_ref()));
                    if let Some((art, bg)) = hit {
                        if (t.artwork_url().is_empty() && !art.is_empty())
                            || (t.artwork_colors().next().is_none() && !bg.is_empty())
                        {
                            songs_changed = true;
                        }
                        if !art.is_empty() {
                            artist_art_map
                                .entry(song_artist_key(t).into_owned())
                                .or_insert_with(|| art.clone());
                        }
                    }
                }

                if songs_changed {
                    let mut builder = SongListBuilder::default();
                    for t in songs.iter() {
                        let mut track = t.to_track();
                        let hit = resolve_song_update(t)
                            .or_else(|| {
                                (!t.album_id().is_empty())
                                    .then(|| album_art_map.get(t.album_id()))
                                    .flatten()
                            })
                            .or_else(|| album_art_map.get(song_album_key(t).as_ref()));
                        if let Some((art, bg)) = hit {
                            if track.artwork_url.is_empty() && !art.is_empty() {
                                track.artwork_url = art.clone();
                            }
                            if track.artwork_colors.is_empty() && !bg.is_empty() {
                                track.artwork_colors = vec![bg.clone()];
                            }
                        }
                        builder.push(&track);
                    }
                    songs_to_write = Some(Arc::new(builder.finish()));
                }
            }

            if !album_art_map.is_empty() {
                if let Some(mut albums) = self.read_albums() {
                    let mut changed = false;
                    for a in albums.iter_mut() {
                        if let Some((art, bg)) = album_art_map.get(&a.id) {
                            if a.artwork_url.is_empty() && !art.is_empty() {
                                a.artwork_url = art.clone();
                                changed = true;
                            }
                            if a.bg_color.is_empty() && !bg.is_empty() {
                                a.bg_color = bg.clone();
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        albums_to_write = Some(albums);
                    }
                }
                if let Some(mut recent) = self.read_recently_added() {
                    let mut changed = false;
                    for item in recent.iter_mut() {
                        if let Some((art, bg)) = album_art_map.get(&item.id) {
                            if item.artwork_url.is_empty() && !art.is_empty() {
                                item.artwork_url = art.clone();
                                changed = true;
                            }
                            if item.bg_color.is_empty() && !bg.is_empty() {
                                item.bg_color = bg.clone();
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        recent_to_write = Some(recent);
                    }
                }
            }

            if !artist_art_map.is_empty()
                && let Some(mut artists) = self.read_artists()
            {
                let mut changed = false;
                for a in artists.iter_mut() {
                    if a.artwork_url.is_empty()
                        && let Some(art) = artist_art_map.get(&a.id)
                    {
                        a.artwork_url = art.clone();
                        changed = true;
                    }
                }
                if changed {
                    artists_to_write = Some(artists);
                }
            }
        }

        let any_changed = songs_to_write.is_some()
            || albums_to_write.is_some()
            || artists_to_write.is_some()
            || recent_to_write.is_some();
        if any_changed {
            let albums_updated = albums_to_write.is_some();
            let _ = self.with_db(|db| {
                if let Some(tracks) = songs_to_write {
                    let _ = db.save_songs(&tracks, &id_map);
                }
                if let Some(items) = albums_to_write {
                    let _ = db.save_albums(&items);
                }
                if let Some(items) = artists_to_write {
                    let _ = db.save_artists(&items);
                }
                if let Some(items) = recent_to_write {
                    let _ = db.save_collection_lockups("recently_added", &items);
                }
            });
            if albums_updated {
                self.invalidate_details_of_kind(LibraryDetailKind::Album);
            }
        }
        any_changed
    }

    /// Returns `(album_id, numeric_catalog_song_id)` pairs for cached albums
    /// that are missing either `artwork_url` or `bg_color` (e.g. after DAAP sync).
    pub fn albums_missing_artwork_or_bg(&self) -> Vec<(String, String)> {
        let (Some(albums), Some(songs)) = (self.read_albums(), self.read_songs()) else {
            return Vec::new();
        };
        let mut missing_ids: std::collections::HashSet<&str> = albums
            .iter()
            .filter(|a| lacks_artwork(a))
            .map(|a| a.id.as_str())
            .collect();
        if missing_ids.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(missing_ids.len());
        // Prefer available tracks first so partially-delisted albums query an
        // active catalog song ID instead of a delisted track's catalog ID.
        for want_unavailable in [false, true] {
            for t in songs.iter() {
                if missing_ids.is_empty() {
                    break;
                }
                if t.is_unavailable() != want_unavailable {
                    continue;
                }
                let cat = t.catalog_id().trim();
                if cat.is_empty() || !cat.chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                let key = song_album_key(t);
                let matched_id = if !t.album_id().is_empty() && missing_ids.contains(t.album_id()) {
                    Some(t.album_id().to_owned())
                } else if missing_ids.contains(key.as_ref()) {
                    Some(key.into_owned())
                } else {
                    None
                };
                if let Some(alb_id) = matched_id {
                    missing_ids.remove(alb_id.as_str());
                    out.push((alb_id, cat.to_owned()));
                }
            }
        }
        out
    }

    /// IDs of cached library albums whose cover is missing, is a signed upload cover
    /// about to expire, or is a catalog cover while a song still has an uploaded one.
    pub fn uploaded_albums_needing_artwork(&self, now_unix: u64) -> Vec<String> {
        let Some(albums) = self.read_albums() else {
            return Vec::new();
        };
        let songs = self.read_songs().unwrap_or_default();
        let with_uploads = albums_with_uploaded_covers(&songs);
        albums
            .iter()
            .filter(|a| a.id.starts_with("l."))
            .filter(|a| {
                a.artwork_url.is_empty()
                    || match signed_artwork_expiry_unix(&a.artwork_url) {
                        Some(expiry) => expiry <= now_unix + ARTWORK_RENEWAL_MARGIN_SECS,
                        None => with_uploads.contains(a.id.as_str()),
                    }
            })
            .map(|a| a.id.clone())
            .collect()
    }

    /// DAAP IDs of songs whose signed cover is about to expire, or that still show the
    /// local image of an upload.
    pub fn songs_with_expiring_artwork(&self, now_unix: u64) -> Vec<u32> {
        let Some(songs) = self.read_songs() else {
            return Vec::new();
        };
        let expiring: HashSet<&str> = songs
            .iter()
            .filter(|song| {
                song.artwork_url().starts_with("file:")
                    || signed_artwork_expiry_unix(song.artwork_url())
                        .is_some_and(|expiry| expiry <= now_unix + ARTWORK_RENEWAL_MARGIN_SECS)
            })
            .map(|song| song.id())
            .collect();
        if expiring.is_empty() {
            return Vec::new();
        }
        self.read_meta()
            .daap_item_id_map
            .iter()
            .filter(|(_, id)| expiring.contains(id.as_str()))
            .map(|(&daap_id, _)| daap_id)
            .collect()
    }

    fn find_songs(&self, filter: SongFilter<'_>) -> Vec<TrackItem> {
        self.with_existing_db(|db| db.find_songs(filter))
            .and_then(Result::ok)
            .unwrap_or_default()
    }

    /// The song with this library or catalog ID, or the songs of the album with this ID.
    fn songs_for_ref(&self, id: &str) -> Vec<TrackItem> {
        if id.starts_with("daap-alb.") {
            return self.songs_of_album(id);
        }
        self.find_songs(SongFilter::Reference(id))
    }

    /// Leaves an item out of the library pages while Apple deletes it. Returns false if it
    /// already was. End with `show_item`, after `remove_item_locally` if Apple deleted it.
    pub fn hide_item(&self, id: &str) -> bool {
        let mut hidden = self.hidden.write().unwrap_or_else(|e| e.into_inner());
        hidden.insert(id.to_owned())
    }

    pub fn show_item(&self, id: &str) {
        let mut hidden = self.hidden.write().unwrap_or_else(|e| e.into_inner());
        hidden.remove(id);
    }

    fn without_hidden_items(&self, mut items: Vec<LockupItem>) -> Vec<LockupItem> {
        let hidden = self.hidden.read().unwrap_or_else(|e| e.into_inner());
        remove_lockups(&mut items, &|item| {
            hidden.contains(&item.id) || hidden.contains(&item.catalog_id)
        });
        items
    }

    pub fn without_hidden_songs(&self, mut tracks: Vec<TrackItem>) -> Vec<TrackItem> {
        let hidden = self.hidden.read().unwrap_or_else(|e| e.into_inner());
        tracks.retain(|track| {
            !is_hidden_song(&hidden, [&track.id, &track.catalog_id, &track.album_id])
        });
        tracks
    }

    fn albums_by_ids(&self, ids: &HashSet<String>) -> Vec<LockupItem> {
        self.with_existing_db(|db| db.albums_by_ids(ids))
            .and_then(Result::ok)
            .unwrap_or_default()
    }

    /// The song with this library or catalog ID.
    pub fn song(&self, id: &str) -> Option<TrackItem> {
        if id.is_empty() {
            return None;
        }
        self.find_songs(SongFilter::LibraryOrCatalogIds(&[id.to_owned()].into()))
            .into_iter()
            .next()
    }

    /// The library songs with exactly this title.
    pub fn songs_titled(&self, title: &str) -> Vec<TrackItem> {
        self.find_songs(SongFilter::Title(title))
    }

    /// The library songs with these IDs, in library order.
    pub fn songs_by_ids(&self, ids: &HashSet<String>) -> Vec<TrackItem> {
        self.find_songs(SongFilter::Ids(ids))
    }

    /// The ID that an edited album or artist has now, if Apple gave its songs another one.
    fn edited_page_now(
        &self,
        id: &str,
        key: for<'a> fn(Song<'a>) -> Cow<'a, str>,
    ) -> Option<String> {
        let song_id = {
            let pages = self.edited_pages.read().unwrap_or_else(|e| e.into_inner());
            pages.get(id)?.clone()
        };
        let songs: SongList = self.songs_by_ids(&[song_id].into()).into_iter().collect();
        let now = songs.iter().next().map(|song| key(song).into_owned())?;
        (now != id).then_some(now)
    }

    fn songs_of_album(&self, key: &str) -> Vec<TrackItem> {
        if !key.starts_with("daap-alb.") {
            return self.find_songs(SongFilter::AlbumId(key));
        }
        let songs = self.read_songs().unwrap_or_default();
        let songs = songs.iter().filter(|song| song_album_key(*song) == key);
        songs.map(|song| song.to_track()).collect()
    }

    fn songs_of_artist(&self, key: &str) -> Vec<TrackItem> {
        if !key.starts_with("daap-art.") {
            return self.find_songs(SongFilter::ArtistId(key));
        }
        let songs = self.read_songs().unwrap_or_default();
        let songs = songs.iter().filter(|song| song_artist_key(*song) == key);
        songs.map(|song| song.to_track()).collect()
    }

    /// Replaces the library songs that have the same IDs, and the albums and artists they
    /// were and are in. Leaves the rest of the library alone, which would take seconds.
    pub fn put_songs(&self, tracks: &[TrackItem]) {
        let ids = tracks.iter().map(|track| track.id.clone()).collect();
        let mut songs: SongList = self.songs_by_ids(&ids).into_iter().collect();
        let mut album_keys = HashSet::new();
        let mut artist_keys = HashSet::new();
        for update in [true, false] {
            let mut pages = self.edited_pages.write().unwrap_or_else(|e| e.into_inner());
            for song in songs.iter() {
                let (album, artist) = (song_album_key(song), song_artist_key(song));
                pages.insert(album.clone().into_owned(), song.id().to_owned());
                pages.insert(artist.clone().into_owned(), song.id().to_owned());
                album_keys.insert(album.into_owned());
                artist_keys.insert(artist.into_owned());
            }
            drop(pages);
            if update {
                let _ = self.with_existing_db(|db| {
                    let _ = db.update_songs(tracks);
                });
                songs = tracks.iter().cloned().collect();
            }
        }

        let group = |songs: Vec<TrackItem>| songs.into_iter().collect::<SongList>();
        let existing = self.read_albums().unwrap_or_default();
        let keys = album_keys.iter();
        let album_artists = self.album_artists_by_song();
        let mut albums = album_lockups(
            &group(keys.flat_map(|key| self.songs_of_album(key)).collect()),
            &existing,
            &album_artists,
        );
        for album in &mut albums {
            if let Some(old) = existing.iter().find(|old| old.id == album.id) {
                album.share_url = old.share_url.clone();
                album.is_favorited = old.is_favorited;
            }
        }
        let existing = self.read_artists().unwrap_or_default();
        let keys = artist_keys.iter();
        let mut artists = artist_lockups(
            &group(keys.flat_map(|key| self.songs_of_artist(key)).collect()),
            &existing,
            &album_artists,
        );
        for artist in &mut artists {
            if let Some(old) = existing.iter().find(|old| old.id == artist.id) {
                artist.is_favorited = old.is_favorited;
            }
        }
        let recent = self.read_recently_added().map(|mut recent| {
            recent.retain(|item| !album_keys.contains(&item.id));
            recent.extend(albums.iter().cloned());
            sort_recently_added(&mut recent);
            recent
        });
        album_keys.extend(artist_keys);
        let _ = self.with_existing_db(|db| {
            let _ = db.update_albums_and_artists(&album_keys, &albums, &artists);
            if let Some(recent) = &recent {
                let _ = db.save_collection_lockups("recently_added", recent);
            }
        });
        self.invalidate_details_of_kind(LibraryDetailKind::Album);
        self.invalidate_details_of_kind(LibraryDetailKind::Artist);
    }

    fn stored_album_artist(&self, song_id: &str) -> Option<String> {
        #[derive(serde::Deserialize)]
        struct Tags {
            #[serde(default)]
            album_artist: String,
        }
        let daap_id = self.daap_id_for_song(song_id)?;
        let tags = self.song_tags::<Tags>(&[daap_id]).remove(&daap_id)?;
        Some(tags.album_artist)
    }

    fn album_artists_by_song(&self) -> HashMap<String, String> {
        self.with_existing_db(|db| db.album_artists_by_song())
            .unwrap_or_else(|| Ok(HashMap::new()))
            .unwrap_or_else(|err| {
                eprintln!("[amuseic-library] could not read album artists: {err}");
                HashMap::new()
            })
    }

    /// Moves songs whose album or artist name was edited to the album or artist of that
    /// name, until Apple assigns the real IDs. One renamed as a whole to a new name keeps its ID.
    /// `album_artists` has the edited album artists by song ID. As on Apple's side, albums with
    /// the same name and album artist are one.
    pub fn regroup_edited_songs(
        &self,
        tracks: &mut [TrackItem],
        album_artists: &HashMap<String, String>,
    ) {
        let edited: HashMap<String, TrackItem> =
            tracks.iter().map(|t| (t.id.clone(), t.clone())).collect();
        let old = self.songs_by_ids(&edited.keys().cloned().collect());
        let old: HashMap<&str, &TrackItem> = old.iter().map(|t| (t.id.as_str(), t)).collect();
        let named = |album_artist: Option<String>, song: &TrackItem| {
            album_artist
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| song.artist_name.clone())
        };
        let old_album_artist = |song: &TrackItem| named(self.stored_album_artist(&song.id), song);
        let new_album_artist = |song: &TrackItem| match edited.get(&song.id) {
            Some(song) => {
                let album_artist = album_artists.get(&song.id).cloned();
                named(
                    album_artist.or_else(|| self.stored_album_artist(&song.id)),
                    song,
                )
            }
            None => old_album_artist(song),
        };
        // Songs that get the same new names end up together, wherever they were.
        let mut album_ids: HashMap<[String; 2], String> = HashMap::new();
        let mut artist_ids: HashMap<String, String> = HashMap::new();
        for track in tracks {
            let Some(old) = old.get(track.id.as_str()) else {
                continue;
            };
            let artist = new_album_artist(old);
            if track.album_name != old.album_name || artist != old_album_artist(old) {
                let names = [&track.album_name, &artist].map(String::clone);
                let id = album_ids.entry(names).or_insert_with(|| {
                    let mut songs = self.find_songs(SongFilter::AlbumName(&track.album_name));
                    songs.retain(|song| {
                        edited
                            .get(&song.id)
                            .is_none_or(|song| song.album_name == track.album_name)
                            && new_album_artist(song) == artist
                    });
                    // An album that already had this album artist wins over one that gets it now.
                    let existing = songs
                        .into_iter()
                        .min_by_key(|song| old_album_artist(song) != artist);
                    if let Some(song) = existing {
                        return song.album_id;
                    }
                    let renamed = !old.album_id.is_empty()
                        && self
                            .find_songs(SongFilter::AlbumId(&old.album_id))
                            .iter()
                            .all(|song| {
                                edited
                                    .get(&song.id)
                                    .is_some_and(|other| other.album_name == track.album_name)
                            });
                    if renamed {
                        return old.album_id.clone();
                    }
                    String::new()
                });
                if *id != old.album_id {
                    track.album_catalog_id.clear();
                }
                track.album_id = id.clone();
            }
            if track.artist_name != old.artist_name {
                track.artists.clear();
                let id = artist_ids
                    .entry(track.artist_name.clone())
                    .or_insert_with(|| {
                        let existing = self
                            .find_songs(SongFilter::ArtistName(&track.artist_name))
                            .into_iter()
                            .find(|song| {
                                edited
                                    .get(&song.id)
                                    .is_none_or(|song| song.artist_name == track.artist_name)
                            });
                        if let Some(song) = existing {
                            return song.artist_id;
                        }
                        let renamed = !old.artist_id.is_empty()
                            && self
                                .find_songs(SongFilter::ArtistId(&old.artist_id))
                                .iter()
                                .all(|song| {
                                    edited
                                        .get(&song.id)
                                        .is_some_and(|other| other.artist_name == track.artist_name)
                                });
                        if renamed {
                            return old.artist_id.clone();
                        }
                        String::new()
                    });
                if *id != old.artist_id {
                    track.artist_catalog_id.clear();
                }
                track.artist_id = id.clone();
            }
        }
    }

    /// Cached playlists keep their own copy of each song, so its tags may be outdated.
    fn update_tags_from_library(&self, tracks: &mut [TrackItem]) {
        let ids = tracks.iter().map(|t| t.id.clone()).collect();
        let songs: HashMap<String, TrackItem> = self
            .songs_by_ids(&ids)
            .into_iter()
            .map(|song| (song.id.clone(), song))
            .collect();
        for track in tracks {
            let Some(song) = songs.get(&track.id) else {
                continue;
            };
            if track.artist_name != song.artist_name {
                track.artist_name = song.artist_name.clone();
                track.artist_id = song.artist_id.clone();
                track.artists = song.artists.clone();
            }
            track.title = song.title.clone();
            track.album_name = song.album_name.clone();
            track.album_id = song.album_id.clone();
            track.album_catalog_id = song.album_catalog_id.clone();
            if track.artist_id == song.artist_id {
                track.artist_catalog_id = song.artist_catalog_id.clone();
            }
            track.track_number = song.track_number;
            track.disc_number = song.disc_number;
            track.composer_name = song.composer_name.clone();
            track.genre_names = song.genre_names.clone();
            track.is_compilation = song.is_compilation;
            if !song.artwork_url.is_empty() {
                track.artwork_url = song.artwork_url.clone();
                track.artwork_colors = song.artwork_colors.clone();
            }
        }
    }

    /// Puts new covers, given as `(url, background colour)` by DAAP ID, on songs that may
    /// already have one. An album takes the cover of its first song.
    pub fn replace_song_artworks(&self, covers: &HashMap<u32, (String, String)>) -> bool {
        let id_map = self.read_meta().daap_item_id_map;
        let cover_by_song: HashMap<&String, &(String, String)> = covers
            .iter()
            .filter(|(_, (url, _))| !url.is_empty())
            .filter_map(|(daap_id, cover)| Some((id_map.get(daap_id)?, cover)))
            .collect();
        let mut tracks = self.songs_by_ids(&cover_by_song.keys().copied().cloned().collect());
        for track in &mut tracks {
            if let Some((url, colour)) = cover_by_song.get(&track.id) {
                track.artwork_url = url.clone();
                track.artwork_colors = Some(colour.clone())
                    .filter(|colour| !colour.is_empty())
                    .into_iter()
                    .collect();
            }
        }
        if !tracks.is_empty() {
            self.put_songs(&tracks);
        }
        !tracks.is_empty()
    }

    /// Applies hydrated artwork URLs and `artwork_colors` onto cached songs, albums,
    /// and recently added. Keys are numeric catalog song IDs or library album IDs.
    /// A catalog cover only fills a missing one; a library album's cover also renews
    /// signed (expiring) covers and restores uploads that a catalog cover replaced.
    /// A signed cover never gives way to a catalog one: that would lose a custom cover.
    pub fn apply_hydrated_album_artworks(
        &self,
        updates: &HashMap<String, (String, Vec<String>)>,
    ) -> bool {
        if updates.is_empty() {
            return false;
        }
        let songs = self.read_songs();
        let is_signed = |url: &str| signed_artwork_expiry_unix(url).is_some();
        // While the album still shows an upload, a catalog cover on one of its songs is right.
        let mut lost_uploads = songs
            .as_deref()
            .map(albums_with_uploaded_covers)
            .unwrap_or_default();
        let albums = self.read_albums().unwrap_or_default();
        for album in albums.iter().filter(|a| is_signed(&a.artwork_url)) {
            lost_uploads.remove(album.id.as_str());
        }
        let replaces = |current: &str, art: &str, album_id: &str| {
            !art.is_empty()
                && current != art
                && (current.is_empty()
                    || (updates.contains_key(album_id)
                        && ((is_signed(current) && !art.contains(".mzstatic.com/"))
                            || (is_signed(art) && lost_uploads.contains(album_id)))))
        };
        let update_for = |catalog_id: &str, album_id: &str| {
            updates.get(catalog_id).or_else(|| updates.get(album_id))
        };
        let mut songs_to_write = None;
        let mut albums_to_write = None;
        let mut recent_to_write = None;
        {
            let mut album_art_map: HashMap<String, (String, String)> = updates
                .iter()
                .map(|(id, (art, colors))| {
                    let bg = colors.first().cloned().unwrap_or_default();
                    (id.clone(), (art.clone(), bg))
                })
                .collect();
            let mut album_colors_map: HashMap<String, Vec<String>> = updates
                .iter()
                .filter(|(_, (_, colors))| !colors.is_empty())
                .map(|(id, (_, colors))| (id.clone(), colors.clone()))
                .collect();
            if let Some(songs) = &songs {
                for t in songs.iter() {
                    let Some((art, colors)) = update_for(t.catalog_id(), t.album_id()) else {
                        continue;
                    };

                    let bg = colors.first().cloned().unwrap_or_default();
                    let key = song_album_key(t).into_owned();
                    album_art_map
                        .entry(key.clone())
                        .or_insert_with(|| (art.clone(), bg.clone()));
                    if !colors.is_empty() {
                        album_colors_map
                            .entry(key)
                            .or_insert_with(|| colors.clone());
                    }
                    if !t.album_id().is_empty() {
                        album_art_map
                            .entry(t.album_id().to_owned())
                            .or_insert_with(|| (art.clone(), bg));
                        if !colors.is_empty() {
                            album_colors_map
                                .entry(t.album_id().to_owned())
                                .or_insert_with(|| colors.clone());
                        }
                    }
                }

                let mut songs_changed = false;
                for t in songs.iter() {
                    let key = song_album_key(t);
                    let direct = updates.get(t.catalog_id());
                    let fallback_art = (!t.album_id().is_empty())
                        .then(|| album_art_map.get(t.album_id()))
                        .flatten()
                        .or_else(|| album_art_map.get(key.as_ref()));
                    let fallback_colors = (!t.album_id().is_empty())
                        .then(|| album_colors_map.get(t.album_id()))
                        .flatten()
                        .or_else(|| album_colors_map.get(key.as_ref()));
                    let art = direct
                        .map(|(a, _)| a.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            fallback_art
                                .map(|(a, _)| a.as_str())
                                .filter(|s| !s.is_empty())
                        })
                        .unwrap_or("");
                    let has_colors = direct.is_some_and(|(_, c)| !c.is_empty())
                        || fallback_colors.is_some_and(|c| !c.is_empty());
                    if replaces(t.artwork_url(), art, t.album_id())
                        || (t.artwork_colors().next().is_none() && has_colors)
                    {
                        songs_changed = true;
                        break;
                    }
                }

                if songs_changed {
                    let mut builder = SongListBuilder::default();
                    for t in songs.iter() {
                        let mut track = t.to_track();
                        let key = song_album_key(t);
                        if let Some((art, colors)) = update_for(&track.catalog_id, &track.album_id)
                        {
                            if replaces(&track.artwork_url, art, &track.album_id) {
                                track.artwork_url = art.clone();
                            }
                            if track.artwork_colors.is_empty() && !colors.is_empty() {
                                track.artwork_colors = colors.clone();
                            }
                        }
                        if track.artwork_url.is_empty()
                            && let Some((art, _)) = (!t.album_id().is_empty())
                                .then(|| album_art_map.get(t.album_id()))
                                .flatten()
                                .or_else(|| album_art_map.get(key.as_ref()))
                            && !art.is_empty()
                        {
                            track.artwork_url = art.clone();
                        }
                        if track.artwork_colors.is_empty()
                            && let Some(colors) = (!t.album_id().is_empty())
                                .then(|| album_colors_map.get(t.album_id()))
                                .flatten()
                                .or_else(|| album_colors_map.get(key.as_ref()))
                            && !colors.is_empty()
                        {
                            track.artwork_colors = colors.clone();
                        }
                        builder.push(&track);
                    }
                    songs_to_write = Some(Arc::new(builder.finish()));
                }
            }
            if !album_art_map.is_empty() {
                if let Some(mut albums) = self.read_albums() {
                    let mut changed = false;
                    for a in albums.iter_mut() {
                        if let Some((art, bg)) = album_art_map.get(&a.id) {
                            if replaces(&a.artwork_url, art, &a.id) {
                                a.artwork_url = art.clone();
                                changed = true;
                            }
                            if a.bg_color.is_empty() && !bg.is_empty() {
                                a.bg_color = bg.clone();
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        albums_to_write = Some(albums);
                    }
                }
                if let Some(mut recent) = self.read_recently_added() {
                    let mut changed = false;
                    for item in recent.iter_mut() {
                        if let Some((art, bg)) = album_art_map.get(&item.id) {
                            if replaces(&item.artwork_url, art, &item.id) {
                                item.artwork_url = art.clone();
                                changed = true;
                            }
                            if item.bg_color.is_empty() && !bg.is_empty() {
                                item.bg_color = bg.clone();
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        recent_to_write = Some(recent);
                    }
                }
            }
        }
        let any_changed =
            songs_to_write.is_some() || albums_to_write.is_some() || recent_to_write.is_some();
        if any_changed {
            let id_map = self.read_meta().daap_item_id_map;
            let albums_updated = albums_to_write.is_some();
            let _ = self.with_db(|db| {
                if let Some(tracks) = songs_to_write {
                    let _ = db.save_songs(&tracks, &id_map);
                }
                if let Some(items) = albums_to_write {
                    let _ = db.save_albums(&items);
                }
                if let Some(items) = recent_to_write {
                    let _ = db.save_collection_lockups("recently_added", &items);
                }
            });
            if albums_updated {
                self.invalidate_details_of_kind(LibraryDetailKind::Album);
            }
        }
        any_changed
    }

    /// Returns `(library_album_ids, library_song_ids)` for albums still missing artwork after
    /// DAAP and catalog hydration (e.g. delisted albums served via AMP library endpoints).
    pub fn albums_missing_library_artwork(&self) -> (Vec<String>, Vec<String>) {
        let (Some(albums), Some(songs)) = (self.read_albums(), self.read_songs()) else {
            return (Vec::new(), Vec::new());
        };
        let mut missing_album_ids: HashSet<&str> = albums
            .iter()
            .filter(|a| lacks_artwork(a))
            .map(|a| a.id.as_str())
            .collect();
        if missing_album_ids.is_empty() {
            return (Vec::new(), Vec::new());
        }

        let mut lib_album_ids: Vec<String> = missing_album_ids
            .iter()
            .filter(|id| id.starts_with("l."))
            .map(|id| (*id).to_owned())
            .collect();
        lib_album_ids.sort();
        lib_album_ids.dedup();

        let mut lib_song_ids = Vec::with_capacity(missing_album_ids.len());
        for want_unavailable in [false, true] {
            for t in songs.iter() {
                if missing_album_ids.is_empty() {
                    break;
                }
                if t.is_unavailable() != want_unavailable {
                    continue;
                }
                let sid = t.id().trim();
                if !sid.starts_with("i.") {
                    continue;
                }
                let key = song_album_key(t);
                let matched_id =
                    if !t.album_id().is_empty() && missing_album_ids.contains(t.album_id()) {
                        Some(t.album_id().to_owned())
                    } else if missing_album_ids.contains(key.as_ref()) {
                        Some(key.into_owned())
                    } else {
                        None
                    };
                if let Some(alb_id) = matched_id {
                    missing_album_ids.remove(alb_id.as_str());
                    lib_song_ids.push(sid.to_owned());
                }
            }
        }
        lib_song_ids.sort();
        lib_song_ids.dedup();
        (lib_album_ids, lib_song_ids)
    }

    /// Applies artwork URLs and `artwork_colors` hydrated from AMP library
    /// endpoints (keyed by `l.*` album ID or `i.*` song ID) onto cached songs,
    /// albums, artists, and recently added.
    pub fn apply_library_hydrated_artworks(
        &self,
        updates: &HashMap<String, (String, Vec<String>)>,
    ) -> bool {
        if updates.is_empty() {
            return false;
        }
        let mut songs_to_write = None;
        let mut albums_to_write = None;
        let mut artists_to_write = None;
        let mut recent_to_write = None;
        {
            let mut album_art_map: HashMap<String, (String, String)> = HashMap::new();
            let mut album_colors_map: HashMap<String, Vec<String>> = HashMap::new();
            let mut artist_art_map: HashMap<String, String> = HashMap::new();

            for (k, (art, colors)) in updates {
                if k.starts_with("l.") && (!art.is_empty() || !colors.is_empty()) {
                    let bg = colors.first().cloned().unwrap_or_default();
                    album_art_map.insert(k.clone(), (art.clone(), bg));
                    if !colors.is_empty() {
                        album_colors_map.insert(k.clone(), colors.clone());
                    }
                }
            }

            if let Some(songs) = self.read_songs() {
                for t in songs.iter() {
                    let hit = updates.get(t.id()).or_else(|| {
                        (!t.album_id().is_empty())
                            .then(|| updates.get(t.album_id()))
                            .flatten()
                    });
                    let Some((art, colors)) = hit else {
                        continue;
                    };
                    let bg = colors.first().cloned().unwrap_or_default();
                    let key = song_album_key(t).into_owned();
                    album_art_map
                        .entry(key.clone())
                        .or_insert_with(|| (art.clone(), bg.clone()));
                    if !colors.is_empty() {
                        album_colors_map
                            .entry(key)
                            .or_insert_with(|| colors.clone());
                    }
                    if !t.album_id().is_empty() {
                        album_art_map
                            .entry(t.album_id().to_owned())
                            .or_insert_with(|| (art.clone(), bg));
                        if !colors.is_empty() {
                            album_colors_map
                                .entry(t.album_id().to_owned())
                                .or_insert_with(|| colors.clone());
                        }
                    }
                    if !art.is_empty() {
                        artist_art_map
                            .entry(song_artist_key(t).into_owned())
                            .or_insert_with(|| art.clone());
                    }
                }

                let mut songs_changed = false;
                for t in songs.iter() {
                    let key = song_album_key(t);
                    let direct = updates.get(t.id());
                    let fallback_art = (!t.album_id().is_empty())
                        .then(|| album_art_map.get(t.album_id()))
                        .flatten()
                        .or_else(|| album_art_map.get(key.as_ref()));
                    let fallback_colors = (!t.album_id().is_empty())
                        .then(|| album_colors_map.get(t.album_id()))
                        .flatten()
                        .or_else(|| album_colors_map.get(key.as_ref()));
                    let art = direct
                        .map(|(a, _)| a.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            fallback_art
                                .map(|(a, _)| a.as_str())
                                .filter(|s| !s.is_empty())
                        })
                        .unwrap_or("");
                    let has_colors = direct.is_some_and(|(_, c)| !c.is_empty())
                        || fallback_colors.is_some_and(|c| !c.is_empty());
                    if (t.artwork_url().is_empty() && !art.is_empty())
                        || (t.artwork_colors().next().is_none() && has_colors)
                    {
                        songs_changed = true;
                        break;
                    }
                }

                if songs_changed {
                    let mut builder = SongListBuilder::default();
                    for t in songs.iter() {
                        let mut track = t.to_track();
                        let key = song_album_key(t);
                        if let Some((art, colors)) = updates.get(track.id.as_str()) {
                            if track.artwork_url.is_empty() && !art.is_empty() {
                                track.artwork_url = art.clone();
                            }
                            if track.artwork_colors.is_empty() && !colors.is_empty() {
                                track.artwork_colors = colors.clone();
                            }
                        }
                        if track.artwork_url.is_empty()
                            && let Some((art, _)) = (!t.album_id().is_empty())
                                .then(|| album_art_map.get(t.album_id()))
                                .flatten()
                                .or_else(|| album_art_map.get(key.as_ref()))
                            && !art.is_empty()
                        {
                            track.artwork_url = art.clone();
                        }
                        if track.artwork_colors.is_empty()
                            && let Some(colors) = (!t.album_id().is_empty())
                                .then(|| album_colors_map.get(t.album_id()))
                                .flatten()
                                .or_else(|| album_colors_map.get(key.as_ref()))
                            && !colors.is_empty()
                        {
                            track.artwork_colors = colors.clone();
                        }
                        builder.push(&track);
                    }
                    songs_to_write = Some(Arc::new(builder.finish()));
                }
            }

            if !album_art_map.is_empty() {
                if let Some(mut albums) = self.read_albums() {
                    let mut changed = false;
                    for a in albums.iter_mut() {
                        if let Some((art, bg)) = album_art_map.get(&a.id) {
                            if a.artwork_url.is_empty() && !art.is_empty() {
                                a.artwork_url = art.clone();
                                changed = true;
                            }
                            if a.bg_color.is_empty() && !bg.is_empty() {
                                a.bg_color = bg.clone();
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        albums_to_write = Some(albums);
                    }
                }
                if let Some(mut recent) = self.read_recently_added() {
                    let mut changed = false;
                    for item in recent.iter_mut() {
                        if let Some((art, bg)) = album_art_map.get(&item.id) {
                            if item.artwork_url.is_empty() && !art.is_empty() {
                                item.artwork_url = art.clone();
                                changed = true;
                            }
                            if item.bg_color.is_empty() && !bg.is_empty() {
                                item.bg_color = bg.clone();
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        recent_to_write = Some(recent);
                    }
                }
            }

            if !artist_art_map.is_empty()
                && let Some(mut artists) = self.read_artists()
            {
                let mut changed = false;
                for a in artists.iter_mut() {
                    if a.artwork_url.is_empty()
                        && let Some(art) = artist_art_map.get(&a.id)
                    {
                        a.artwork_url = art.clone();
                        changed = true;
                    }
                }
                if changed {
                    artists_to_write = Some(artists);
                }
            }
        }

        let any_changed = songs_to_write.is_some()
            || albums_to_write.is_some()
            || artists_to_write.is_some()
            || recent_to_write.is_some();
        if any_changed {
            let id_map = self.read_meta().daap_item_id_map;
            let albums_updated = albums_to_write.is_some();
            let _ = self.with_db(|db| {
                if let Some(tracks) = songs_to_write {
                    let _ = db.save_songs(&tracks, &id_map);
                }
                if let Some(items) = albums_to_write {
                    let _ = db.save_albums(&items);
                }
                if let Some(items) = artists_to_write {
                    let _ = db.save_artists(&items);
                }
                if let Some(items) = recent_to_write {
                    let _ = db.save_collection_lockups("recently_added", &items);
                }
            });
            if albums_updated {
                self.invalidate_details_of_kind(LibraryDetailKind::Album);
            }
        }
        any_changed
    }

    /// True when the synced library holds no such album or artist, in its songs or saved pages.
    pub fn lacks_page(&self, kind: LibraryDetailKind, id: &str, lang: &str) -> bool {
        self.has_collection("songs")
            && !self.has_songs_of(kind, id)
            && self.get_detail(kind, id, lang).is_none()
    }

    fn has_songs_of(&self, kind: LibraryDetailKind, id: &str) -> bool {
        let (songs, moved) = match kind {
            LibraryDetailKind::Album => (
                self.songs_of_album(id),
                self.edited_page_now(id, song_album_key),
            ),
            LibraryDetailKind::Artist => (
                self.songs_of_artist(id),
                self.edited_page_now(id, song_artist_key),
            ),
            LibraryDetailKind::Playlist | LibraryDetailKind::PlaylistFolder => return false,
        };
        !self.without_hidden_songs(songs).is_empty()
            || moved.is_some_and(|moved| self.has_songs_of(kind, &moved))
    }

    pub fn local_artist_detail(&self, id: &str) -> Option<PageData> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut tracks = self.without_hidden_songs(self.songs_of_artist(trimmed));
        if tracks.is_empty() {
            let moved = self.edited_page_now(trimmed, song_artist_key)?;
            return self.local_artist_detail(&moved);
        }
        tracks.sort_by(|a, b| {
            a.album_name
                .to_lowercase()
                .cmp(&b.album_name.to_lowercase())
                .then_with(|| a.disc_number.cmp(&b.disc_number))
                .then_with(|| a.track_number.cmp(&b.track_number))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
        let album_keys = tracks.iter().map(|t| track_album_key(t).into_owned());
        let mut artist_albums = self.albums_by_ids(&album_keys.collect());
        artist_albums.sort_by_key(|a| a.title.to_lowercase());

        let artists = self.read_artists();
        let cached_artist = artists
            .as_ref()
            .and_then(|arts| arts.iter().find(|a| a.id == trimmed));
        let first = tracks.first()?;
        let title = cached_artist
            .map(|a| a.title.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| first.artist_name.clone());
        let artwork_url = cached_artist
            .map(|a| a.artwork_url.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                tracks
                    .iter()
                    .find(|t| !t.artwork_url.is_empty())
                    .map(|t| t.artwork_url.clone())
            })
            .unwrap_or_default();

        let mut shelves = Vec::new();
        if !artist_albums.is_empty() {
            shelves.push(ShelfSection {
                id: format!("library-artist-albums-{trimmed}"),
                title: "Albums".into(),
                kind: "lockup".into(),
                items: artist_albums,
                ..Default::default()
            });
        }
        Some(PageData {
            title,
            subtitle: "Artist".into(),
            artist_id: trimmed.to_owned(),
            artwork_url,
            resource_id: trimmed.to_owned(),
            resource_kind: "library-artists".into(),
            in_library: true,
            shelves,
            tracks,
            ..Default::default()
        })
    }

    pub fn find_playlist_id_by_daap_id(&self, daap_id: u32) -> Option<String> {
        if daap_id == 0 {
            return None;
        }
        self.read_meta()
            .daap_container_id_map
            .get(&daap_id)
            .cloned()
    }

    pub fn find_daap_container_id(&self, id: &str) -> Option<u32> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix("daap.pl.")
            && let Ok(parsed) = rest.parse::<u32>()
            && parsed > 0
        {
            return Some(parsed);
        }
        let meta = self.read_meta();
        for (&daap_id, stored_id) in &meta.daap_container_id_map {
            if daap_id > 0 && stored_id == trimmed {
                return Some(daap_id);
            }
        }
        if let Some(playlists) = self.read_playlists()
            && let Some(matched) = find_playlist_recursive(&playlists, trimmed)
        {
            for (&daap_id, stored_id) in &meta.daap_container_id_map {
                if daap_id > 0 && stored_id == &matched.id {
                    return Some(daap_id);
                }
            }
        }
        None
    }

    pub fn is_playlist_editable(&self, id: &str) -> Option<bool> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.read_playlists()
            .as_deref()
            .and_then(|pls| find_playlist_recursive(pls, trimmed))
            .map(|p| p.can_edit)
    }

    /// Updates collaboration metadata (`has_collaboration`, `is_collaborative_host`,
    /// `catalog_id`) on a cached playlist (including inside nested folders) and
    /// persists `playlists.json` when changed.
    pub fn update_playlist_collaboration_meta(
        &self,
        id: &str,
        has_collaboration: bool,
        is_collaborative_host: bool,
        catalog_id: &str,
    ) {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return;
        }
        fn update_rec(
            items: &mut [LockupItem],
            id: &str,
            has_collaboration: bool,
            is_collaborative_host: bool,
            catalog_id: &str,
        ) -> bool {
            let mut changed = false;
            for item in items.iter_mut() {
                if item.id == id || (!item.catalog_id.is_empty() && item.catalog_id == id) {
                    if item.has_collaboration != has_collaboration {
                        item.has_collaboration = has_collaboration;
                        changed = true;
                    }
                    if item.is_collaborative_host != is_collaborative_host {
                        item.is_collaborative_host = is_collaborative_host;
                        changed = true;
                    }
                    if !has_collaboration {
                        if !item.collaboration_invite_url.is_empty() {
                            item.collaboration_invite_url.clear();
                            changed = true;
                        }
                        if item.collaboration_invite_type != 0 {
                            item.collaboration_invite_type = 0;
                            changed = true;
                        }
                        if item.collaboration_invite_expiration != 0 {
                            item.collaboration_invite_expiration = 0;
                            changed = true;
                        }
                    }
                    if !catalog_id.is_empty() && item.catalog_id != catalog_id {
                        item.catalog_id = catalog_id.to_owned();
                        changed = true;
                    }
                }
                if !item.children.is_empty()
                    && update_rec(
                        &mut item.children,
                        id,
                        has_collaboration,
                        is_collaborative_host,
                        catalog_id,
                    )
                {
                    changed = true;
                }
            }
            changed
        }
        if let Some(mut pls) = self.read_playlists()
            && update_rec(
                &mut pls,
                trimmed,
                has_collaboration,
                is_collaborative_host,
                catalog_id.trim(),
            )
        {
            let cmap = self.read_meta().daap_container_id_map;
            let _ = self.with_db(|db| {
                let _ = db.save_playlists(&pls, &cmap);
            });
        }
    }

    /// Persists updated collaboration invite URL and/or invite type on a cached playlist
    /// (including inside nested folders) so reopening Manage Collaboration reuses the
    /// current invite link without regenerating it.
    pub fn update_playlist_collaboration_invite(
        &self,
        id: &str,
        invite_url: Option<&str>,
        invite_type: Option<u32>,
    ) {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return;
        }
        fn update_rec(
            items: &mut [LockupItem],
            id: &str,
            invite_url: Option<&str>,
            invite_type: Option<u32>,
        ) -> bool {
            let mut changed = false;
            for item in items.iter_mut() {
                if item.id == id || (!item.catalog_id.is_empty() && item.catalog_id == id) {
                    if let Some(url) = invite_url {
                        let u = url.trim();
                        if item.collaboration_invite_url != u {
                            item.collaboration_invite_url = u.to_owned();
                            changed = true;
                        }
                    }
                    if let Some(itype) = invite_type
                        && item.collaboration_invite_type != itype
                    {
                        item.collaboration_invite_type = itype;
                        changed = true;
                    }
                }
                if !item.children.is_empty()
                    && update_rec(&mut item.children, id, invite_url, invite_type)
                {
                    changed = true;
                }
            }
            changed
        }
        if let Some(mut pls) = self.read_playlists()
            && update_rec(&mut pls, trimmed, invite_url, invite_type)
        {
            let cmap = self.read_meta().daap_container_id_map;
            let _ = self.with_db(|db| {
                let _ = db.save_playlists(&pls, &cmap);
            });
        }
    }

    pub fn local_playlist_detail(&self, id: &str, fetched_tracks: Vec<TrackItem>) -> PageData {
        self.local_playlist_detail_with_extra(id, fetched_tracks, &HashMap::new())
    }

    pub fn local_playlist_detail_from_db(&self, id: &str) -> Option<PageData> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return None;
        }
        let playlists = self.read_playlists();
        let cached_pl = playlists
            .as_deref()
            .and_then(|pls| find_playlist_recursive(pls, trimmed));

        if let Some(daap_id) = self.find_daap_container_id(trimmed)
            && let Some((stub_tracks, collaborators)) = self
                .with_existing_db(|db| db.load_container_membership(i64::from(daap_id)).ok())
                .flatten()
            && !stub_tracks.is_empty()
        {
            let mut page = self.local_playlist_detail(trimmed, stub_tracks);
            if !collaborators.is_empty() {
                page.collaborators = collaborators;
            }
            return Some(page);
        }

        if cached_pl.is_some_and(|p| p.is_favorite_songs)
            && let Some(songs) = self.songs_all()
        {
            let favs: Vec<TrackItem> = songs
                .iter()
                .filter(|s| s.is_favorited())
                .map(|s| s.to_track())
                .collect();
            return Some(self.local_playlist_detail(trimmed, favs));
        }

        None
    }

    pub fn local_playlist_detail_with_extra(
        &self,
        id: &str,
        fetched_tracks: Vec<TrackItem>,
        extra_by_daap_id: &HashMap<u32, TrackItem>,
    ) -> PageData {
        let trimmed = id.trim();
        let playlists = self.read_playlists();
        let cached_pl = playlists
            .as_deref()
            .and_then(|pls| find_playlist_recursive(pls, trimmed));
        let meta = self.read_meta();
        let music_videos = self.read_music_videos();
        let (playlist_only_songs, subscribed_playlist_songs) = self
            .with_existing_db(|db| {
                (
                    db.load_playlist_only_songs(),
                    db.load_subscribed_playlist_songs(),
                )
            })
            .unwrap_or_default();
        let mut playlist_only_by_key: HashMap<&str, &TrackItem> = HashMap::new();
        for track in playlist_only_songs.values() {
            if !track.id.is_empty() {
                playlist_only_by_key.insert(track.id.as_str(), track);
            }
            if !track.catalog_id.is_empty() {
                playlist_only_by_key.insert(track.catalog_id.as_str(), track);
            }
        }

        let parse_daap_id = |raw: &str| raw.strip_prefix("daap.")?.parse::<u32>().ok();
        let mapped_id = |raw: &str| {
            let daap_id = parse_daap_id(raw)?;
            meta.daap_item_id_map.get(&daap_id)
        };
        let wanted: HashSet<String> = fetched_tracks
            .iter()
            .flat_map(|t| {
                [
                    t.id.as_str(),
                    t.catalog_id.as_str(),
                    mapped_id(&t.id).map_or("", String::as_str),
                ]
            })
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        let mut by_id: HashMap<String, Arc<TrackItem>> = HashMap::new();
        let mut by_cat: HashMap<String, Arc<TrackItem>> = HashMap::new();
        let mut keep = |track: TrackItem| {
            let track = Arc::new(track);
            if !track.id.is_empty() {
                by_id.insert(track.id.clone(), Arc::clone(&track));
            }
            if !track.catalog_id.is_empty() {
                by_cat.insert(track.catalog_id.clone(), track);
            }
        };
        for song in self.find_songs(SongFilter::LibraryOrCatalogIds(&wanted)) {
            keep(song);
        }
        for t in music_videos.iter().flat_map(|(_, tracks)| tracks) {
            if wanted.contains(t.id.as_str()) || wanted.contains(t.catalog_id.as_str()) {
                keep(t.clone());
            }
        }
        let tracks: Vec<TrackItem> = fetched_tracks
            .into_iter()
            .map(|mut t| {
                let playlist_only = parse_daap_id(&t.id)
                    .and_then(|did| {
                        extra_by_daap_id
                            .get(&did)
                            .or_else(|| playlist_only_songs.get(&did))
                    })
                    .or_else(|| {
                        (!t.id.is_empty())
                            .then(|| playlist_only_by_key.get(t.id.as_str()).copied())
                            .flatten()
                    })
                    .or_else(|| {
                        (!t.catalog_id.is_empty())
                            .then(|| playlist_only_by_key.get(t.catalog_id.as_str()).copied())
                            .flatten()
                    });
                let subscribed = (!t.catalog_id.is_empty())
                    .then(|| subscribed_playlist_songs.get(&t.catalog_id))
                    .flatten()
                    .or_else(|| {
                        (!t.id.is_empty())
                            .then(|| subscribed_playlist_songs.get(&t.id))
                            .flatten()
                    });
                let cached = by_id
                    .get(&t.id)
                    .map(Arc::as_ref)
                    .or_else(|| by_id.get(mapped_id(&t.id)?).map(Arc::as_ref))
                    .or(playlist_only)
                    .or_else(|| by_cat.get(&t.catalog_id).map(Arc::as_ref))
                    .or(subscribed);
                if let Some(c) = cached {
                    t.in_library = c.in_library;
                    if (t.id.is_empty() || t.id.starts_with("daap."))
                        && !c.id.is_empty()
                        && !c.id.starts_with("daap.")
                    {
                        t.id = c.id.clone();
                    }
                    if t.catalog_id.is_empty() && !c.catalog_id.is_empty() {
                        t.catalog_id = c.catalog_id.clone();
                    }
                    if t.title.is_empty() && !c.title.is_empty() {
                        t.title = c.title.clone();
                    }
                    if t.artist_name.is_empty() && !c.artist_name.is_empty() {
                        t.artist_name = c.artist_name.clone();
                    }
                    if t.album_name.is_empty() && !c.album_name.is_empty() {
                        t.album_name = c.album_name.clone();
                    }
                    if t.duration_ms == 0 && c.duration_ms > 0 {
                        t.duration_ms = c.duration_ms;
                    }
                    if t.artwork_url.is_empty() && !c.artwork_url.is_empty() {
                        t.artwork_url = c.artwork_url.clone();
                    }
                    if t.artwork_colors.is_empty() && !c.artwork_colors.is_empty() {
                        t.artwork_colors = c.artwork_colors.clone();
                    }
                    if t.artist_id.is_empty() && !c.artist_id.is_empty() {
                        t.artist_id = c.artist_id.clone();
                    }
                    if t.artists.is_empty() && !c.artists.is_empty() {
                        t.artists = c.artists.clone();
                    }
                    if t.album_id.is_empty() && !c.album_id.is_empty() {
                        t.album_id = c.album_id.clone();
                    }
                    if t.album_catalog_id.is_empty() {
                        t.album_catalog_id = c.album_catalog_id.clone();
                    }
                    if t.artist_catalog_id.is_empty() {
                        t.artist_catalog_id = c.artist_catalog_id.clone();
                    }
                    if t.preview_url.is_empty() && !c.preview_url.is_empty() {
                        t.preview_url = c.preview_url.clone();
                    }
                    if t.share_url.is_empty() && !c.share_url.is_empty() {
                        t.share_url = c.share_url.clone();
                    }
                    if !t.is_favorited && c.is_favorited {
                        t.is_favorited = true;
                    }
                    if t.rating == 0 && c.rating != 0 {
                        t.rating = c.rating;
                    }
                    if !t.is_explicit && c.is_explicit {
                        t.is_explicit = true;
                    }
                    if t.composer_name.is_empty() && !c.composer_name.is_empty() {
                        t.composer_name = c.composer_name.clone();
                    }
                    if t.genre_names.is_empty() && !c.genre_names.is_empty() {
                        t.genre_names = c.genre_names.clone();
                    }
                    if t.date_added_unix == 0 && c.date_added_unix > 0 {
                        t.date_added_unix = c.date_added_unix;
                    }
                    if !t.is_compilation && c.is_compilation {
                        t.is_compilation = true;
                    }
                    if !t.is_unavailable && c.is_unavailable {
                        t.is_unavailable = true;
                    }
                }
                t
            })
            .collect();

        let title = cached_pl
            .map(|p| p.title.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Playlist".into());
        let subtitle = cached_pl
            .map(|p| p.subtitle.clone())
            .unwrap_or_else(|| "Playlist".into());
        let has_custom_artwork = cached_pl.is_some_and(|p| !p.artwork_url.is_empty());
        let artwork_url = cached_pl
            .map(|p| p.artwork_url.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                tracks
                    .iter()
                    .find(|t| !t.artwork_url.is_empty())
                    .map(|t| t.artwork_url.clone())
            })
            .unwrap_or_default();
        let bg_color = cached_pl
            .map(|p| p.bg_color.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if has_custom_artwork {
                    None
                } else {
                    tracks
                        .iter()
                        .find_map(|t| t.artwork_colors.first().cloned())
                }
            })
            .unwrap_or_default();
        let is_dark_ambient = is_hex_color_dark(&bg_color);
        let catalog_id = cached_pl.map(|p| p.catalog_id.clone()).unwrap_or_default();
        let editorial_notes = cached_pl.map(|p| p.description.clone()).unwrap_or_default();
        let is_favorited = cached_pl.map(|p| p.is_favorited).unwrap_or(false);
        let has_collaboration = cached_pl.map(|p| p.has_collaboration).unwrap_or(false);
        let is_collaborative_host = cached_pl.map(|p| p.is_collaborative_host).unwrap_or(false);
        let collaboration_invite_url = cached_pl
            .map(|p| p.collaboration_invite_url.clone())
            .unwrap_or_default();
        let collaboration_invite_type = cached_pl.map(|p| p.collaboration_invite_type).unwrap_or(0);
        let collaboration_invite_expiration = cached_pl
            .map(|p| p.collaboration_invite_expiration)
            .unwrap_or(0);
        let is_public = cached_pl.map(|p| p.is_public).unwrap_or(false);
        let share_url = cached_pl.map(|p| p.share_url.clone()).unwrap_or_default();
        let can_edit = cached_pl.map(|p| p.can_edit).unwrap_or(false);

        PageData {
            title,
            subtitle,
            artwork_url,
            bg_color,
            is_dark_ambient,
            editorial_notes,
            resource_id: trimmed.to_owned(),
            resource_kind: "library-playlists".into(),
            catalog_id,
            in_library: true,
            is_favorited,
            can_edit,
            is_public,
            has_collaboration,
            is_collaborative_host,
            collaboration_invite_url,
            collaboration_invite_type,
            collaboration_invite_expiration,
            share_url,
            tracks,
            ..Default::default()
        }
    }

    pub fn local_playlist_folder(&self, id: &str) -> Option<PageData> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return None;
        }
        let playlists = self.without_hidden_items(self.read_playlists()?);
        fn find_folder<'a>(items: &'a [LockupItem], id: &str) -> Option<&'a LockupItem> {
            for item in items {
                if item.id == id {
                    return Some(item);
                }
                if let Some(found) = find_folder(&item.children, id) {
                    return Some(found);
                }
            }
            None
        }
        let folder = find_folder(&playlists, trimmed)?;
        let shelves = if folder.children.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: format!("library-folder-{trimmed}"),
                title: folder.title.clone(),
                kind: "lockup".into(),
                items: folder.children.clone(),
                ..Default::default()
            }]
        };
        Some(PageData {
            title: folder.title.clone(),
            subtitle: "Folder".into(),
            resource_id: trimmed.to_owned(),
            resource_kind: "library-playlist-folders".into(),
            in_library: true,
            shelves,
            ..Default::default()
        })
    }

    pub fn save_songs_shared(&self, tracks: Arc<SongList>) {
        let id_map = self.read_meta().daap_item_id_map;
        let _ = self.with_db(|db| {
            let _ = db.save_songs(&tracks, &id_map);
        });
    }

    fn save_songs_shared_with_map(&self, tracks: Arc<SongList>, id_map: &HashMap<u32, String>) {
        let mut meta = self.read_meta();
        meta.daap_item_id_map = id_map.clone();
        let _ = self.with_db(|db| {
            let _ = db.save_songs(&tracks, id_map);
            let _ = db.save_sync_meta(&meta);
        });
    }

    pub fn save_albums(&self, mut items: Vec<LockupItem>) {
        self.fill_album_items_from_songs(&mut items);
        let _ = self.with_db(|db| {
            let _ = db.save_albums(&items);
        });
    }

    fn fill_album_items_from_songs(&self, items: &mut [LockupItem]) {
        if let Some(songs) = self.read_songs() {
            fill_album_metadata_from_songs(items, &songs);
        }
    }

    /// Saving fills the items in already, so this only reads the songs, which takes a second
    /// in a large library, when an item would show without an artist or cover.
    fn fill_blank_album_items(&self, items: &mut [LockupItem]) {
        let is_blank = |item: &LockupItem| {
            item.kind == "library-albums"
                && (item.subtitle.is_empty() || item.artwork_url.is_empty())
        };
        if items.iter().any(is_blank) {
            self.fill_album_items_from_songs(items);
        }
    }

    pub fn save_artists(&self, items: Vec<LockupItem>) {
        let _ = self.with_db(|db| {
            let _ = db.save_artists(&items);
        });
    }

    pub fn save_playlists(&self, items: Vec<LockupItem>) {
        let cmap = self.read_meta().daap_container_id_map;
        let _ = self.with_db(|db| {
            let _ = db.save_playlists(&items, &cmap);
        });
    }

    /// Moves a playlist in the saved list and returns the ID of the folder it left, or
    /// `None` when nothing moved.
    pub fn move_playlist_locally(&self, id: &str, folder_id: &str) -> Option<String> {
        let mut playlists = self.read_playlists()?;
        let old_folder_id = move_to_folder(&mut playlists, id, folder_id)?;
        self.save_playlists(playlists);
        Some(old_folder_id)
    }

    /// Puts a playlist back in `old_folder_id`, unless it has left `folder_id` since.
    pub fn undo_playlist_move(&self, id: &str, folder_id: &str, old_folder_id: &str) {
        let playlists = self.read_playlists().unwrap_or_default();
        let current = find_with_folder(&playlists, id, PLAYLISTS_ROOT_ID);
        if current.is_some_and(|(_, current_id)| current_id == folder_id) {
            self.move_playlist_locally(id, old_folder_id);
        }
    }

    fn save_playlists_with_map(
        &self,
        items: Vec<LockupItem>,
        container_id_map: &HashMap<u32, String>,
    ) {
        let mut meta = self.read_meta();
        meta.daap_container_id_map = container_id_map.clone();
        let _ = self.with_db(|db| {
            let _ = db.save_playlists(&items, container_id_map);
            let _ = db.save_sync_meta(&meta);
        });
    }

    pub fn save_made_for_you(&self, items: Vec<LockupItem>) {
        let _ = self.with_db(|db| {
            let _ = db.save_collection_lockups("made_for_you", &items);
        });
    }

    pub fn save_recently_added(&self, mut items: Vec<LockupItem>) {
        self.fill_album_items_from_songs(&mut items);
        let _ = self.with_db(|db| {
            let _ = db.save_collection_lockups("recently_added", &items);
        });
    }

    pub fn save_music_videos(&self, items: Vec<LockupItem>, tracks: Vec<TrackItem>) {
        let id_map = self.read_meta().daap_item_id_map;
        let _ = self.with_db(|db| {
            let _ = db.save_music_videos(&items, &tracks, &id_map);
        });
    }

    fn save_music_videos_with_map(
        &self,
        items: Vec<LockupItem>,
        tracks: Vec<TrackItem>,
        id_map: &HashMap<u32, String>,
    ) {
        let mut meta = self.read_meta();
        meta.daap_item_id_map = id_map.clone();
        let _ = self.with_db(|db| {
            let _ = db.save_music_videos(&items, &tracks, id_map);
            let _ = db.save_sync_meta(&meta);
        });
    }

    pub fn songs_all(&self) -> Option<Arc<SongList>> {
        self.read_songs()
    }

    /// One window of the whole library in `sort` order, and the number of songs in that window.
    pub fn songs_window(
        &self,
        offset: usize,
        limit: usize,
        sort: SongSort,
    ) -> Option<(Vec<TrackItem>, usize)> {
        let songs = self.read_songs()?;
        let hidden = self.hidden.read().unwrap_or_else(|e| e.into_inner());
        let mut visible: Vec<Song<'_>> = songs
            .iter()
            .filter(|song| {
                !is_hidden_song(&hidden, [song.id(), song.catalog_id(), song.album_id()])
            })
            .collect();
        drop(hidden);
        sort.apply(&mut visible);
        let window: Vec<TrackItem> = visible
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|song| song.to_track())
            .collect();
        let count = window.len();
        Some((window, count))
    }

    /// Up to `limit` songs matching `term` by title, artist, album, album artist or genre, closest
    /// first. `None` when the library is not stored.
    pub fn songs_containing(&self, term: &str, limit: usize) -> Option<Vec<TrackItem>> {
        let songs = self.read_songs()?;
        let album_artists = self.album_artists_by_song();
        let hidden = self.hidden.read().unwrap_or_else(|e| e.into_inner());
        let shown = songs.iter().filter(|song| {
            !is_hidden_song(&hidden, [song.id(), song.catalog_id(), song.album_id()])
        });
        let found = LibraryQuery::new(term).rank_songs_with(shown, limit, |text, song| {
            push_album_artist(text, song, &album_artists);
            for genre in song.genre_names() {
                text.push(' ');
                text.push_str(genre);
            }
        });
        Some(found)
    }

    /// The IDs of the artists matching `term` by their own name or by an artist name on their
    /// songs, closest first. `None` when the library is not stored.
    pub fn artists_matching(&self, term: &str) -> Option<Vec<String>> {
        let (songs, artists) = (self.read_songs()?, self.read_artists()?);
        let found = rank_artists(&mut LibraryQuery::new(term), &artists, Some(&songs));
        Some(found.into_iter().map(|artist| artist.id.clone()).collect())
    }

    pub fn playlists_items(&self) -> Option<Vec<LockupItem>> {
        let items = filter_named_playlists(&self.read_playlists()?);
        Some(self.without_hidden_items(items))
    }

    pub fn recently_added_page(&self) -> Option<PageData> {
        let mut items = self.without_hidden_items(self.read_recently_added()?);
        self.fill_blank_album_items(&mut items);
        let shelves = if items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "library-recently-added".into(),
                title: "Recently Added".into(),
                kind: "lockup".into(),
                items,
                tracks: Vec::new(),
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "Recently Added".into(),
            shelves,
            ..Default::default()
        })
    }

    pub fn albums_with_covers(&self) -> HashSet<String> {
        let albums = self.read_albums().unwrap_or_default().into_iter();
        albums
            .filter(|album| !album.artwork_url.is_empty())
            .map(|album| album.id)
            .collect()
    }

    pub fn albums_page(&self) -> Option<PageData> {
        let mut items = self.without_hidden_items(self.read_albums()?);
        self.fill_blank_album_items(&mut items);
        let shelves = if items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "library-albums".into(),
                title: "Albums".into(),
                kind: "lockup".into(),
                items,
                tracks: Vec::new(),
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "Albums".into(),
            shelves,
            ..Default::default()
        })
    }

    pub fn artists_page(&self) -> Option<PageData> {
        let items = self.read_artists()?;
        let shelves = if items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "library-artists".into(),
                title: "Artists".into(),
                kind: "lockup".into(),
                items,
                tracks: Vec::new(),
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "Artists".into(),
            shelves,
            ..Default::default()
        })
    }

    pub fn playlists_page(&self) -> Option<PageData> {
        let items = self
            .read_playlists()
            .as_deref()
            .map(filter_named_playlists)?;
        let items = self.without_hidden_items(items);
        let shelves = if items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "library-folder-p.playlistsroot".into(),
                title: "All Playlists".into(),
                kind: "lockup".into(),
                items,
                tracks: Vec::new(),
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "All Playlists".into(),
            shelves,
            ..Default::default()
        })
    }

    pub fn made_for_you_page(&self) -> Option<PageData> {
        let items = self.without_hidden_items(self.read_made_for_you()?);
        let shelves = if items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "library-made-for-you".into(),
                title: "Made for You".into(),
                kind: "lockup".into(),
                items,
                tracks: Vec::new(),
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "Made for You".into(),
            shelves,
            ..Default::default()
        })
    }

    pub fn music_videos_page(&self) -> Option<PageData> {
        let (items, tracks) = self.read_music_videos()?;
        let items = self.without_hidden_items(items);
        let tracks = self.without_hidden_songs(tracks);
        let shelves = if items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "lib-music-videos".into(),
                title: "Music Videos".into(),
                kind: "lockup".into(),
                items,
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "Music Videos".into(),
            subtitle: if tracks.is_empty() {
                "Music videos you add to your library will appear here.".into()
            } else {
                format!("{} videos", tracks.len())
            },
            shelves,
            tracks,
            ..Default::default()
        })
    }

    pub fn composers_page(&self) -> Option<PageData> {
        let songs = self.read_songs()?;
        let mut by_composer: HashMap<String, (usize, String)> = HashMap::new();
        for t in songs.iter() {
            let Some(name) = song_composer(t) else {
                continue;
            };
            let entry = by_composer
                .entry(name.to_owned())
                .or_insert_with(|| (0, String::new()));
            entry.0 += 1;
            if entry.1.is_empty() && !t.artwork_url().is_empty() {
                entry.1 = t.artwork_url().to_owned();
            }
        }
        let mut items: Vec<LockupItem> = by_composer
            .into_iter()
            .map(|(name, (count, artwork_url))| {
                let route_path = Route::LibraryComposer { name: name.clone() }.canonical_path();
                LockupItem {
                    id: format!("composer:{name}"),
                    kind: "library-composers".into(),
                    title: name,
                    subtitle: if count == 1 {
                        "1 song".into()
                    } else {
                        format!("{count} songs")
                    },
                    artwork_url,
                    route_path,
                    ..Default::default()
                }
            })
            .collect();
        items.sort_by_key(|a| a.title.to_lowercase());
        let shelves = if items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "library-composers".into(),
                title: "Composers".into(),
                kind: "lockup".into(),
                items,
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "Composers".into(),
            shelves,
            ..Default::default()
        })
    }

    pub fn genres_page(&self) -> Option<PageData> {
        let songs = self.read_songs()?;
        let mut by_genre: HashMap<String, (usize, String)> = HashMap::new();
        for t in songs.iter() {
            let Some(genre) = song_genre(t) else {
                continue;
            };
            let entry = by_genre
                .entry(genre.to_owned())
                .or_insert_with(|| (0, String::new()));
            entry.0 += 1;
            if entry.1.is_empty() && !t.artwork_url().is_empty() {
                entry.1 = t.artwork_url().to_owned();
            }
        }
        let mut items: Vec<LockupItem> = by_genre
            .into_iter()
            .map(|(name, (count, artwork_url))| {
                let route_path = Route::LibraryGenre { name: name.clone() }.canonical_path();
                LockupItem {
                    id: format!("genre:{name}"),
                    kind: "library-genres".into(),
                    title: name,
                    subtitle: if count == 1 {
                        "1 song".into()
                    } else {
                        format!("{count} songs")
                    },
                    artwork_url,
                    route_path,
                    ..Default::default()
                }
            })
            .collect();
        items.sort_by_key(|a| a.title.to_lowercase());
        let shelves = if items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "library-genres".into(),
                title: "Genres".into(),
                kind: "lockup".into(),
                items,
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "Genres".into(),
            shelves,
            ..Default::default()
        })
    }

    /// The library songs that `composers_page` counts under the composer `name`.
    pub fn composer_page(&self, name: &str) -> PageData {
        self.songs_named_page(name, song_composer)
    }

    /// The library songs that `genres_page` counts under the genre `name`.
    pub fn genre_page(&self, name: &str) -> PageData {
        self.songs_named_page(name, song_genre)
    }

    fn songs_named_page(
        &self,
        name: &str,
        name_of: for<'a> fn(Song<'a>) -> Option<&'a str>,
    ) -> PageData {
        let songs = self.read_songs().unwrap_or_default();
        let named = songs.iter().filter(|song| name_of(*song) == Some(name));
        PageData {
            title: name.to_owned(),
            tracks: self.without_hidden_songs(named.map(|song| song.to_track()).collect()),
            ..Default::default()
        }
    }

    pub fn compilations_page(&self) -> Option<PageData> {
        let mut albums = self.without_hidden_items(self.read_albums()?);
        self.fill_album_items_from_songs(&mut albums);
        let items: Vec<LockupItem> = albums
            .into_iter()
            .filter(|a| a.is_compilation || a.subtitle.eq_ignore_ascii_case("Various Artists"))
            .collect();
        let shelves = if items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "library-compilations".into(),
                title: "Compilations".into(),
                kind: "lockup".into(),
                items,
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "Compilations".into(),
            shelves,
            ..Default::default()
        })
    }

    pub fn tv_and_movies_page(&self) -> Option<PageData> {
        let (items, tracks) = self.read_music_videos().unwrap_or_default();
        let tv_items: Vec<LockupItem> = self
            .without_hidden_items(items)
            .into_iter()
            .filter(|it| {
                matches!(
                    it.kind.as_str(),
                    "tv-episodes" | "tv-shows" | "music-movies" | "uploaded-videos"
                )
            })
            .collect();
        let tv_tracks: Vec<TrackItem> = self
            .without_hidden_songs(tracks)
            .into_iter()
            .filter(|t| {
                matches!(
                    t.kind.as_str(),
                    "tv-episodes" | "tv-shows" | "music-movies" | "uploaded-videos"
                )
            })
            .collect();
        let shelves = if tv_items.is_empty() {
            Vec::new()
        } else {
            vec![ShelfSection {
                id: "library-tv-and-movies".into(),
                title: "TV & Movies".into(),
                kind: "lockup".into(),
                items: tv_items,
                ..Default::default()
            }]
        };
        Some(PageData {
            title: "TV & Movies".into(),
            subtitle: if tv_tracks.is_empty() && shelves.is_empty() {
                "TV shows and movies you add to your library will appear here.".into()
            } else {
                String::new()
            },
            shelves,
            tracks: tv_tracks,
            ..Default::default()
        })
    }

    pub fn get_detail(&self, kind: LibraryDetailKind, id: &str, lang: &str) -> Option<PageData> {
        if id.is_empty() {
            return None;
        }
        let mut page = self
            .with_existing_db(|db| db.get_detail(kind, id, lang, DETAIL_STORE_VERSION))
            .flatten()?;
        if kind == LibraryDetailKind::Playlist {
            self.update_tags_from_library(&mut page.tracks);
        }
        if kind == LibraryDetailKind::Playlist
            && self.enrich_detail_tracks_artwork_from_library(&mut page)
        {
            let to_save = page.clone();
            let _ = self.with_db(|db| {
                let _ = db.save_detail(kind, id, lang, DETAIL_STORE_VERSION, &to_save);
            });
        }
        Some(page)
    }

    pub fn save_detail(&self, kind: LibraryDetailKind, id: &str, lang: &str, page: PageData) {
        if id.is_empty() {
            return;
        }
        let _ = self.with_db(|db| {
            let _ = db.save_detail(kind, id, lang, DETAIL_STORE_VERSION, &page);
        });
    }

    pub fn invalidate_detail(&self, kind: LibraryDetailKind, id: &str) {
        if id.is_empty() {
            return;
        }
        let _ = self.with_existing_db(|db| {
            let _ = db.invalidate_detail(kind, id);
        });
    }

    pub fn invalidate_details_of_kind(&self, kind: LibraryDetailKind) {
        let _ = self.with_existing_db(|db| {
            let _ = db.invalidate_details_of_kind(kind);
        });
    }

    /// Called after a library sync with the collections that refetched successfully,
    /// so one failed collection doesn't leave the others' detail pages stale.
    pub fn invalidate_details_after_sync(
        &self,
        synced: &[LibraryCollection],
        playlist_fingerprints: &[(String, String)],
        force_full: bool,
    ) {
        if synced.contains(&LibraryCollection::Albums) {
            self.invalidate_details_of_kind(LibraryDetailKind::Album);
        }
        if synced.contains(&LibraryCollection::Artists) {
            self.invalidate_details_of_kind(LibraryDetailKind::Artist);
        }
        if synced.contains(&LibraryCollection::Playlists) {
            self.invalidate_details_of_kind(LibraryDetailKind::PlaylistFolder);
            if force_full {
                self.invalidate_details_of_kind(LibraryDetailKind::Playlist);
            }
        }
        self.invalidate_changed_playlist_details(playlist_fingerprints);
    }

    pub fn invalidate_changed_playlist_details(
        &self,
        new_fingerprints: &[(String, String)],
    ) -> Vec<String> {
        let old_map: HashMap<String, String> =
            self.read_meta().playlist_fingerprints.into_iter().collect();
        let new_map: HashMap<&str, &str> = new_fingerprints
            .iter()
            .map(|(id, ts)| (id.as_str(), ts.as_str()))
            .collect();

        let mut changed = Vec::new();
        for (id, old_ts) in &old_map {
            match new_map.get(id.as_str()) {
                Some(new_ts) if *new_ts == old_ts.as_str() => {}
                _ => changed.push(id.clone()),
            }
        }
        for (id, _) in new_fingerprints {
            if !old_map.contains_key(id) {
                changed.push(id.clone());
            }
        }
        for id in &changed {
            self.invalidate_detail(LibraryDetailKind::Playlist, id);
        }
        changed
    }

    pub fn search_local(&self, term: &str) -> Option<PageData> {
        let (songs, albums, artists, playlists, music_videos) = self.with_existing_db(|db| {
            (
                db.load_songs(),
                db.load_albums(),
                db.load_artists(),
                db.load_playlists(),
                db.load_music_videos(),
            )
        })?;
        let has_any = songs.is_some()
            || albums.is_some()
            || artists.is_some()
            || playlists.is_some()
            || music_videos.is_some();
        if !has_any {
            return None;
        }

        let mut query = LibraryQuery::new(term);
        let mut shelves = Vec::new();

        if !query.is_empty() {
            if let Some(songs) = songs.as_ref() {
                let album_artists = self.album_artists_by_song();
                let tracks =
                    query.rank_songs_with(songs.iter(), SEARCH_RESULT_LIMIT, |text, song| {
                        push_album_artist(text, song, &album_artists);
                    });
                if !tracks.is_empty() {
                    shelves.push(ShelfSection {
                        id: "library-search-songs".into(),
                        title: "Songs".into(),
                        kind: "song_grid".into(),
                        items: Vec::new(),
                        tracks,
                        ..Default::default()
                    });
                }
            }

            if let Some(albums) = albums.as_ref() {
                let items = query.rank_items(albums, SEARCH_RESULT_LIMIT);
                if !items.is_empty() {
                    shelves.push(ShelfSection {
                        id: "library-search-library-albums".into(),
                        title: "Albums".into(),
                        kind: "lockup".into(),
                        items,
                        tracks: Vec::new(),
                        ..Default::default()
                    });
                }
            }

            if let Some(artists) = artists.as_ref() {
                let items: Vec<_> = rank_artists(&mut query, artists, songs.as_deref())
                    .into_iter()
                    .take(SEARCH_RESULT_LIMIT)
                    .cloned()
                    .collect();
                if !items.is_empty() {
                    shelves.push(ShelfSection {
                        id: "library-search-library-artists".into(),
                        title: "Artists".into(),
                        kind: "lockup".into(),
                        items,
                        tracks: Vec::new(),
                        ..Default::default()
                    });
                }
            }

            if let Some((videos, _)) = music_videos.as_ref() {
                let items: Vec<LockupItem> = query
                    .rank_items(videos, SEARCH_RESULT_LIMIT)
                    .into_iter()
                    .map(|mut l| {
                        l.aspect_ratio = "wide".into();
                        l
                    })
                    .collect();
                if !items.is_empty() {
                    shelves.push(ShelfSection {
                        id: "library-search-library-music-videos".into(),
                        title: "Music Videos".into(),
                        kind: "lockup".into(),
                        items,
                        tracks: Vec::new(),
                        ..Default::default()
                    });
                }
            }

            if let Some(playlists) = playlists.as_ref() {
                let items = query.rank_items(playlists, SEARCH_RESULT_LIMIT);
                if !items.is_empty() {
                    shelves.push(ShelfSection {
                        id: "library-search-library-playlists".into(),
                        title: "Playlists".into(),
                        kind: "lockup".into(),
                        items,
                        tracks: Vec::new(),
                        ..Default::default()
                    });
                }
            }
        }

        Some(PageData {
            title: format!("Results for “{term}”"),
            subtitle: "Your Library".into(),
            shelves,
            ..Default::default()
        })
    }

    /// Grows with every `remove_item_locally`. A playlist loaded across a change can list removed songs.
    pub fn removals(&self) -> u64 {
        self.removals.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn remove_item_locally(&self, id: &str) {
        if id.is_empty() {
            return;
        }
        let mut albums_to_write = None;
        let mut playlists_to_write = None;
        let mut made_for_you_to_write = None;
        let mut recent_to_write = None;
        let mut videos_to_write = None;
        let songs = self.songs_for_ref(id).into_iter().map(|song| song.id);
        let removed_songs: HashSet<String> = songs.collect();
        if let Some(mut albums) = self.read_albums() {
            let before = albums.len();
            albums.retain(|a| a.id != id && a.catalog_id != id);
            if albums.len() != before {
                albums_to_write = Some(albums);
            }
        }
        if let Some(mut playlists) = self.read_playlists()
            && remove_lockups(&mut playlists, &|p| p.id == id || p.catalog_id == id)
        {
            playlists_to_write = Some(playlists);
        }
        if let Some(mut mfy) = self.read_made_for_you() {
            let before = mfy.len();
            mfy.retain(|p| p.id != id && p.catalog_id != id);
            if mfy.len() != before {
                made_for_you_to_write = Some(mfy);
            }
        }
        if let Some(mut recent) = self.read_recently_added() {
            let before = recent.len();
            recent.retain(|r| r.id != id && r.catalog_id != id);
            if recent.len() != before {
                recent_to_write = Some(recent);
            }
        }
        if let Some((mut items, mut tracks)) = self.read_music_videos() {
            let before = items.len() + tracks.len();
            items.retain(|v| v.id != id && v.catalog_id != id);
            tracks.retain(|t| t.id != id && t.catalog_id != id);
            if items.len() + tracks.len() != before {
                videos_to_write = Some((items, tracks));
            }
        }
        self.invalidate_detail(LibraryDetailKind::Album, id);
        self.invalidate_detail(LibraryDetailKind::Artist, id);
        self.invalidate_detail(LibraryDetailKind::Playlist, id);
        self.invalidate_detail(LibraryDetailKind::PlaylistFolder, id);
        let mut removed_tracks = removed_songs.clone();
        removed_tracks.insert(id.to_owned());
        if let Some(Err(err)) =
            self.with_existing_db(|db| db.remove_tracks_from_playlist_details(&removed_tracks))
        {
            eprintln!("[amuseic-library] could not remove {id} from the saved playlists: {err}");
        }
        self.removals
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        if !removed_songs.is_empty()
            || albums_to_write.is_some()
            || playlists_to_write.is_some()
            || made_for_you_to_write.is_some()
            || recent_to_write.is_some()
            || videos_to_write.is_some()
        {
            let meta = self.read_meta();
            let removed_vec: Vec<String> = removed_songs.iter().cloned().collect();
            let _ = self.with_db(|db| {
                let _ = db.change_songs(&removed_songs, &[]);
                if !removed_vec.is_empty() {
                    let _ = db.remove_item_from_all_containers(&removed_vec);
                }
                if let Some(items) = albums_to_write {
                    let _ = db.save_albums(&items);
                }
                if let Some(items) = playlists_to_write {
                    let _ = db.save_playlists(&items, &meta.daap_container_id_map);
                }
                if let Some(items) = made_for_you_to_write {
                    let _ = db.save_collection_lockups("made_for_you", &items);
                }
                if let Some(items) = recent_to_write {
                    let _ = db.save_collection_lockups("recently_added", &items);
                }
                if let Some((items, tracks)) = videos_to_write {
                    let _ = db.save_music_videos(&items, &tracks, &meta.daap_item_id_map);
                }
            });
            if !removed_songs.is_empty() {
                self.rebuild_daap_derived_collections();
            }
        }
    }

    pub fn set_item_liked_state_locally(&self, kind: &str, id: &str, liked_state: i64, lang: &str) {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return;
        }
        let _ = self.with_existing_db(|db| {
            let _ = db.update_liked_state_local(kind, trimmed, liked_state);
        });
        let favorited = liked_state == 2;
        let kind_lower = kind.to_ascii_lowercase();
        if kind_lower.contains("playlist")
            || trimmed.starts_with("p.")
            || trimmed.starts_with("pl.")
            || trimmed.starts_with("daap.pl.")
        {
            if let Some(mut page) = self.get_detail(LibraryDetailKind::Playlist, trimmed, lang) {
                page.is_favorited = favorited;
                self.save_detail(LibraryDetailKind::Playlist, trimmed, lang, page);
            }
            return;
        }
        if kind_lower.contains("album") {
            if let Some(mut page) = self.get_detail(LibraryDetailKind::Album, trimmed, lang) {
                page.is_favorited = favorited;
                self.save_detail(LibraryDetailKind::Album, trimmed, lang, page);
            }
            return;
        }
        // For songs, invalidate only the Favourite Songs smart playlist cache so opening it
        // reflects the new star immediately without wiping any other playlist/album cache.
        if let Some(playlists) = self.read_playlists() {
            for pl in &playlists {
                if pl.is_favorite_songs && !pl.id.is_empty() {
                    self.invalidate_detail(LibraryDetailKind::Playlist, &pl.id);
                }
            }
        }
    }

    pub fn add_playlist_tracks_locally(&self, playlist_id: &str, track_ids: &[String], lang: &str) {
        let pid = playlist_id.trim();
        if pid.is_empty() || track_ids.is_empty() {
            return;
        }
        let wanted: HashSet<String> = track_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if wanted.is_empty() {
            return;
        }
        let mut by_key: HashMap<String, TrackItem> = HashMap::new();
        for song in self.find_songs(SongFilter::LibraryOrCatalogIds(&wanted)) {
            if !song.id.is_empty() {
                by_key.insert(song.id.clone(), song.clone());
            }
            if !song.catalog_id.is_empty() {
                by_key.insert(song.catalog_id.clone(), song);
            }
        }
        let subscribed = self
            .with_existing_db(|db| db.load_subscribed_playlist_songs())
            .unwrap_or_default();
        let meta = self.read_meta();
        let reverse_item_map: HashMap<&str, u32> = meta
            .daap_item_id_map
            .iter()
            .map(|(&daap_id, lib_id)| (lib_id.as_str(), daap_id))
            .collect();

        let mut resolved_tracks = Vec::with_capacity(track_ids.len());
        let mut membership_inputs = Vec::with_capacity(track_ids.len());
        for raw_id in track_ids {
            let tid = raw_id.trim();
            if tid.is_empty() {
                continue;
            }
            let track = by_key
                .get(tid)
                .cloned()
                .or_else(|| subscribed.get(tid).cloned())
                .unwrap_or_else(|| TrackItem {
                    id: tid.to_owned(),
                    catalog_id: if tid.bytes().all(|b| b.is_ascii_digit()) {
                        tid.to_owned()
                    } else {
                        String::new()
                    },
                    ..Default::default()
                });
            let daap_id = track
                .id
                .strip_prefix("daap.")
                .and_then(|s| s.parse::<u32>().ok())
                .or_else(|| reverse_item_map.get(track.id.as_str()).copied())
                .unwrap_or(0);
            membership_inputs.push(ContainerItemInput {
                track: track.clone(),
                daap_id,
            });
            resolved_tracks.push(track);
        }

        if let Some(container_daap_id) = self.find_daap_container_id(pid) {
            let _ = self.with_db(|db| {
                let _ = db.append_container_items(i64::from(container_daap_id), &membership_inputs);
            });
        }
        if let Some(mut cached) = self.get_detail(LibraryDetailKind::Playlist, pid, lang) {
            cached.tracks.extend(resolved_tracks);
            self.save_detail(LibraryDetailKind::Playlist, pid, lang, cached);
        }
    }

    pub fn remove_playlist_tracks_locally(
        &self,
        playlist_id: &str,
        track_ids: &[String],
        lang: &str,
    ) {
        let pid = playlist_id.trim();
        if pid.is_empty() || track_ids.is_empty() {
            return;
        }
        if let Some(container_daap_id) = self.find_daap_container_id(pid) {
            let _ = self.with_existing_db(|db| {
                let _ = db.remove_container_items(i64::from(container_daap_id), track_ids);
            });
        }
        let remove_set: HashSet<&str> = track_ids.iter().map(|s| s.trim()).collect();
        if let Some(mut cached) = self.get_detail(LibraryDetailKind::Playlist, pid, lang) {
            let before = cached.tracks.len();
            cached.tracks.retain(|t| {
                !remove_set.contains(t.id.as_str())
                    && (t.catalog_id.is_empty() || !remove_set.contains(t.catalog_id.as_str()))
            });
            if cached.tracks.len() != before {
                self.save_detail(LibraryDetailKind::Playlist, pid, lang, cached);
            }
        }
    }

    pub fn clear_all(&self) {
        self.hidden
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        {
            let mut db_guard = self.db.write().unwrap_or_else(|e| e.into_inner());
            *db_guard = None;
        }
        {
            let mut progress = self.progress.write().unwrap_or_else(|e| e.into_inner());
            *progress = LibrarySyncProgress::default();
        }
        if let Some(dir) = self.root_dir.as_deref() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn enrich_detail_tracks_artwork_from_library(&self, page: &mut PageData) -> bool {
        if !page
            .tracks
            .iter()
            .any(|t| t.artwork_url.is_empty() || t.artwork_colors.is_empty())
        {
            return false;
        }

        let mut wanted_ids: HashSet<&str> = HashSet::new();
        let mut wanted_albums: HashSet<&str> = HashSet::new();
        for t in &page.tracks {
            if !t.artwork_url.is_empty() && !t.artwork_colors.is_empty() {
                continue;
            }
            if !t.id.is_empty() {
                wanted_ids.insert(t.id.as_str());
            }
            if !t.catalog_id.is_empty() {
                wanted_ids.insert(t.catalog_id.as_str());
            }
            if !t.album_id.is_empty() {
                wanted_albums.insert(t.album_id.as_str());
            }
        }

        let mut by_id: HashMap<String, (String, Vec<String>)> = HashMap::new();
        let mut by_cat: HashMap<String, (String, Vec<String>)> = HashMap::new();
        let mut record = |id: &str, cat: &str, art: &str, colors: &[String]| {
            if art.is_empty() && colors.is_empty() {
                return;
            }
            if !id.is_empty() && wanted_ids.contains(id) {
                by_id.insert(id.to_owned(), (art.to_owned(), colors.to_vec()));
            }
            if !cat.is_empty() && wanted_ids.contains(cat) {
                by_cat.insert(cat.to_owned(), (art.to_owned(), colors.to_vec()));
            }
        };

        if let Some(songs) = self.read_songs() {
            for song in songs.iter() {
                if wanted_ids.contains(song.id()) || wanted_ids.contains(song.catalog_id()) {
                    let t = song.to_track();
                    record(&t.id, &t.catalog_id, &t.artwork_url, &t.artwork_colors);
                }
            }
        }
        if let Some((_, mvs)) = self.read_music_videos() {
            for t in &mvs {
                if wanted_ids.contains(t.id.as_str()) || wanted_ids.contains(t.catalog_id.as_str())
                {
                    record(&t.id, &t.catalog_id, &t.artwork_url, &t.artwork_colors);
                }
            }
        }

        let mut album_art: HashMap<String, (String, String)> = HashMap::new();
        if !wanted_albums.is_empty()
            && let Some(albums) = self.read_albums()
        {
            for a in albums {
                if wanted_albums.contains(a.id.as_str())
                    && (!a.artwork_url.is_empty() || !a.bg_color.is_empty())
                {
                    album_art.insert(a.id.clone(), (a.artwork_url.clone(), a.bg_color.clone()));
                }
            }
        }

        let mut changed = false;
        for t in &mut page.tracks {
            if let Some((art, colors)) = by_id.get(&t.id).or_else(|| by_cat.get(&t.catalog_id)) {
                if t.artwork_url.is_empty() && !art.is_empty() {
                    t.artwork_url = art.clone();
                    changed = true;
                }
                if t.artwork_colors.is_empty() && !colors.is_empty() {
                    t.artwork_colors = colors.clone();
                    changed = true;
                }
            }
            if (t.artwork_url.is_empty() || t.artwork_colors.is_empty())
                && let Some((art, bg)) = album_art.get(&t.album_id)
            {
                if t.artwork_url.is_empty() && !art.is_empty() {
                    t.artwork_url = art.clone();
                    changed = true;
                }
                if t.artwork_colors.is_empty() && !bg.is_empty() {
                    t.artwork_colors.push(bg.clone());
                    changed = true;
                }
            }
        }

        if page.artwork_url.is_empty()
            && let Some(art) = page
                .tracks
                .iter()
                .find(|t| !t.artwork_url.is_empty())
                .map(|t| t.artwork_url.clone())
        {
            page.artwork_url = art;
            changed = true;
        }

        changed
    }
}

fn filter_named_playlists(items: &[LockupItem]) -> Vec<LockupItem> {
    items
        .iter()
        .filter(|item| !item.title.trim().is_empty())
        .map(|item| {
            let mut cloned = item.clone();
            if !cloned.children.is_empty() {
                cloned.children = filter_named_playlists(&cloned.children);
            }
            cloned
        })
        .collect()
}

fn find_playlist_recursive<'a>(items: &'a [LockupItem], id: &str) -> Option<&'a LockupItem> {
    for item in items {
        if item.id == id || (!item.catalog_id.is_empty() && item.catalog_id == id) {
            return Some(item);
        }
        if !item.children.is_empty()
            && let Some(found) = find_playlist_recursive(&item.children, id)
        {
            return Some(found);
        }
    }
    None
}

fn srgb_to_linear(channel: u8) -> f64 {
    let v = f64::from(channel) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub fn is_hex_color_dark(hex: &str) -> bool {
    let h = hex.trim().trim_start_matches('#');
    if h.len() != 6 {
        return false;
    }
    let Ok(r) = u8::from_str_radix(&h[0..2], 16) else {
        return false;
    };
    let Ok(g) = u8::from_str_radix(&h[2..4], 16) else {
        return false;
    };
    let Ok(b) = u8::from_str_radix(&h[4..6], 16) else {
        return false;
    };
    let lum = 0.2224952 * srgb_to_linear(r)
        + 0.71689504 * srgb_to_linear(g)
        + 0.060609758 * srgb_to_linear(b);
    lum < 0.43
}

fn fnv1a_64(input: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Newest first, at most as many as the page shows.
fn sort_recently_added(items: &mut Vec<LockupItem>) {
    items.sort_by(|a, b| {
        b.date_added_unix
            .cmp(&a.date_added_unix)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    items.truncate(200);
}

/// The album artist of an album, if its songs name only one. Otherwise a compilation has the artist
/// all its songs share, and other albums that of their first song.
fn album_artist<'a>(songs: &[Song<'a>], album_artists: &'a HashMap<String, String>) -> &'a str {
    let mut names: HashSet<&str> = songs
        .iter()
        .filter_map(|song| album_artists.get(song.id()).map(String::as_str))
        .collect();
    let mut artists = songs.iter().map(|song| song.artist_name().trim());
    if names.len() != 1 && !songs.iter().any(|song| song.is_compilation()) {
        return artists.find(|name| !name.is_empty()).unwrap_or_default();
    }
    // A single song says nothing about the rest of the compilation.
    if names.is_empty() && songs.len() > 1 {
        names = artists.collect();
    }
    let shared = names.iter().next().filter(|_| names.len() == 1);
    shared
        .copied()
        .filter(|name| !name.is_empty())
        .unwrap_or("Various Artists")
}

/// Groups songs into albums, sorted by title. Covers that no song has come from `existing`.
/// `album_artists` is by song ID.
fn album_lockups(
    songs: &SongList,
    existing: &[LockupItem],
    album_artists: &HashMap<String, String>,
) -> Vec<LockupItem> {
    let mut album_art_by_id: HashMap<String, String> = HashMap::new();
    let mut album_art_by_title: HashMap<String, String> = HashMap::new();
    let mut album_bg_by_id: HashMap<String, String> = HashMap::new();
    let mut album_bg_by_title: HashMap<String, String> = HashMap::new();
    let catalog_ids: HashMap<&str, &str> = existing
        .iter()
        .map(|a| (a.id.as_str(), a.catalog_id.as_str()))
        .collect();
    for a in existing {
        let key = a.title.trim().to_ascii_lowercase();
        if !a.artwork_url.is_empty() {
            if !a.id.is_empty() {
                album_art_by_id.insert(a.id.clone(), a.artwork_url.clone());
            }
            if !key.is_empty() {
                album_art_by_title
                    .entry(key.clone())
                    .or_insert_with(|| a.artwork_url.clone());
            }
        }
        if !a.bg_color.is_empty() {
            if !a.id.is_empty() {
                album_bg_by_id.insert(a.id.clone(), a.bg_color.clone());
            }
            if !key.is_empty() {
                album_bg_by_title
                    .entry(key)
                    .or_insert_with(|| a.bg_color.clone());
            }
        }
    }

    let mut album_groups: HashMap<Cow<str>, Vec<Song>> = HashMap::new();
    for song in songs.iter() {
        album_groups
            .entry(song_album_key(song))
            .or_default()
            .push(song);
    }

    let mut albums: Vec<LockupItem> = Vec::with_capacity(album_groups.len());
    for (key, group) in album_groups {
        let key = key.into_owned();
        let Some(first) = group.first() else {
            continue;
        };
        let title = if !first.album_name().trim().is_empty() {
            first.album_name().trim().to_owned()
        } else {
            first.title().trim().to_owned()
        };
        let is_compilation = group.iter().any(|t| t.is_compilation());
        let subtitle = album_artist(&group, album_artists).to_owned();
        let cover_song = group
            .iter()
            .filter(|t| !t.artwork_url().is_empty())
            .min_by_key(|t| t.position());
        let artwork_url = cover_song
            .map(|t| t.artwork_url().to_owned())
            .or_else(|| album_art_by_id.get(&key).cloned())
            .or_else(|| {
                let k = title.to_ascii_lowercase();
                album_art_by_title.get(&k).cloned()
            })
            .unwrap_or_default();
        let is_new_cover = album_art_by_id
            .get(&key)
            .is_some_and(|art| *art != artwork_url);
        let bg_color = cover_song
            .filter(|_| is_new_cover)
            .and_then(|t| t.artwork_colors().next().map(str::to_owned))
            .or_else(|| {
                // The saved color belongs to the cover that the user replaced.
                if is_custom_artwork(&artwork_url) {
                    return None;
                }
                album_bg_by_id
                    .get(&key)
                    .or_else(|| album_bg_by_title.get(&title.to_ascii_lowercase()))
                    .cloned()
            })
            .or_else(|| {
                group
                    .iter()
                    .find_map(|t| t.artwork_colors().next().map(str::to_owned))
            })
            .unwrap_or_default();
        let is_explicit = group.iter().any(|t| t.is_explicit());
        let date_added_unix = group.iter().map(|t| t.date_added_unix()).max().unwrap_or(0);
        let catalog_id = catalog_ids.get(key.as_str()).copied().unwrap_or_default();
        albums.push(LockupItem {
            catalog_id: catalog_id.to_owned(),
            id: key.clone(),
            kind: "library-albums".into(),
            title,
            subtitle,
            artwork_url,
            bg_color,
            route_path: format!("/library/albums/{key}"),
            is_explicit,
            aspect_ratio: "square".into(),
            in_library: true,
            is_compilation,
            date_added_unix,
            ..Default::default()
        });
    }
    albums.sort_by_key(|a| a.title.to_lowercase());
    albums
}

fn set_album_catalog_id(album: &mut LockupItem, catalog_ids: &HashMap<String, String>) -> bool {
    match catalog_ids.get(&album.id) {
        Some(catalog_id) if album.catalog_id != *catalog_id => {
            album.catalog_id.clone_from(catalog_id);
            true
        }
        _ => false,
    }
}

/// Groups songs into artists, sorted by name, with their pictures from `existing`. Each is named by
/// the album artist most of its songs have, or else by its first song. `album_artists` is by song ID.
fn artist_lockups(
    songs: &SongList,
    existing: &[LockupItem],
    album_artists: &HashMap<String, String>,
) -> Vec<LockupItem> {
    let mut artist_art_by_id: HashMap<String, String> = HashMap::new();
    let mut artist_art_by_name: HashMap<String, String> = HashMap::new();
    for a in existing {
        if !a.artwork_url.is_empty() {
            if !a.id.is_empty() {
                artist_art_by_id.insert(a.id.clone(), a.artwork_url.clone());
            }
            let key = a.title.trim().to_ascii_lowercase();
            if !key.is_empty() {
                artist_art_by_name
                    .entry(key)
                    .or_insert_with(|| a.artwork_url.clone());
            }
        }
    }

    let mut artist_groups: HashMap<Cow<str>, Vec<Song>> = HashMap::new();
    for song in songs.iter() {
        if song.artist_name().trim().is_empty() && song.artist_id().trim().is_empty() {
            continue;
        }
        artist_groups
            .entry(song_artist_key(song))
            .or_default()
            .push(song);
    }

    let mut artists: Vec<LockupItem> = Vec::with_capacity(artist_groups.len());
    for (key, group) in artist_groups {
        let key = key.into_owned();
        let mut names: HashMap<&str, usize> = HashMap::new();
        for name in group.iter().filter_map(|t| album_artists.get(t.id())) {
            *names.entry(name).or_default() += 1;
        }
        let name = names
            .into_iter()
            .max_by_key(|&(name, songs)| (songs, name))
            .map(|(name, _)| name)
            .or_else(|| {
                let mut artists = group.iter().map(|t| t.artist_name().trim());
                artists.find(|name| !name.is_empty())
            })
            .map(str::to_owned)
            .unwrap_or_else(|| "Unknown Artist".into());
        let artwork_url = artist_art_by_id
            .get(&key)
            .cloned()
            .or_else(|| {
                let k = name.to_ascii_lowercase();
                artist_art_by_name.get(&k).cloned()
            })
            .or_else(|| {
                group
                    .iter()
                    .find(|t| !t.artwork_url().is_empty())
                    .map(|t| t.artwork_url().to_owned())
            })
            .unwrap_or_default();
        let date_added_unix = group.iter().map(|t| t.date_added_unix()).max().unwrap_or(0);
        // One library artist can hold songs by several Apple Music artists.
        let mut linked = group
            .iter()
            .map(|t| t.artist_catalog_id())
            .filter(|id| !id.is_empty());
        let catalog_id = linked
            .next()
            .filter(|first| linked.all(|id| id == *first))
            .unwrap_or_default();
        artists.push(LockupItem {
            id: key.clone(),
            catalog_id: catalog_id.to_owned(),
            kind: "library-artists".into(),
            title: name,
            subtitle: "Artist".into(),
            artwork_url,
            route_path: format!("/library/artist/{key}"),
            aspect_ratio: "circle".into(),
            in_library: true,
            date_added_unix,
            ..Default::default()
        });
    }
    artists.sort_by_key(|a| a.title.to_lowercase());
    artists
}

/// Removes matching items, also inside playlist folders. Returns whether there were any.
fn remove_lockups(items: &mut Vec<LockupItem>, matches: &dyn Fn(&LockupItem) -> bool) -> bool {
    let before = items.len();
    items.retain(|item| !matches(item));
    let mut removed = items.len() != before;
    for item in items {
        removed |= remove_lockups(&mut item.children, matches);
    }
    removed
}

fn insert_into_folder(
    items: &mut Vec<LockupItem>,
    folder_id: &str,
    child: LockupItem,
) -> Result<(), Box<LockupItem>> {
    if folder_id == PLAYLISTS_ROOT_ID {
        items.push(child);
        return Ok(());
    }
    let mut pending = child;
    for item in items.iter_mut() {
        if item.id == folder_id {
            if !item.is_folder {
                item.is_folder = true;
                item.kind = "library-playlist-folders".into();
                item.route_path = format!("/library/playlist-folder/{}", item.id);
                item.subtitle = "Folder".into();
                item.can_edit = false;
            }
            item.children.push(pending);
            return Ok(());
        }
        match insert_into_folder(&mut item.children, folder_id, pending) {
            Ok(()) => return Ok(()),
            Err(returned) => pending = *returned,
        }
    }
    Err(Box::new(pending))
}

/// The item with this ID and the ID of the folder it is in, starting from `folder_id`.
fn find_with_folder<'a>(
    items: &'a [LockupItem],
    id: &str,
    folder_id: &'a str,
) -> Option<(&'a LockupItem, &'a str)> {
    items.iter().find_map(|item| {
        if item.id == id {
            Some((item, folder_id))
        } else {
            find_with_folder(&item.children, id, &item.id)
        }
    })
}

/// Moves an item to another folder and returns the ID of the one it left. Returns `None`
/// and changes nothing when it is already there, or when either of them is missing.
fn move_to_folder(items: &mut Vec<LockupItem>, id: &str, folder_id: &str) -> Option<String> {
    let (item, old_folder_id) = find_with_folder(items, id, PLAYLISTS_ROOT_ID)?;
    let (item, old_folder_id) = (item.clone(), old_folder_id.to_owned());
    let inside_itself =
        item.id == folder_id || find_with_folder(&item.children, folder_id, id).is_some();
    let folder_exists = folder_id == PLAYLISTS_ROOT_ID
        || find_with_folder(items, folder_id, PLAYLISTS_ROOT_ID).is_some();
    if old_folder_id == folder_id || inside_itself || !folder_exists {
        return None;
    }
    remove_lockups(items, &|other| other.id == id);
    insert_into_folder(items, folder_id, item).ok()?;
    Some(old_folder_id)
}

fn song_composer(song: Song<'_>) -> Option<&str> {
    let composer = song.composer_name().trim();
    (!composer.is_empty()).then_some(composer)
}

fn song_genre(song: Song<'_>) -> Option<&str> {
    let genre = song.genre_names().next()?.trim();
    (!genre.is_empty()).then_some(genre)
}

fn song_album_key<'a>(song: Song<'a>) -> Cow<'a, str> {
    daap_album_key(
        song.album_id(),
        song.album_name(),
        song.artist_name(),
        song.is_compilation(),
        song.id(),
    )
}

/// Whether the cover or its color has to be fetched. Apple has no color for a cover the user
/// set, and the catalog's does not fit it, so those need none.
fn lacks_artwork(album: &LockupItem) -> bool {
    album.artwork_url.is_empty()
        || (album.bg_color.is_empty() && !is_custom_artwork(&album.artwork_url))
}

/// IDs of albums with at least one song whose cover is a signed upload.
fn albums_with_uploaded_covers(songs: &SongList) -> HashSet<&str> {
    songs
        .iter()
        .filter(|t| signed_artwork_expiry_unix(t.artwork_url()).is_some())
        .map(|t| t.album_id())
        .collect()
}

fn track_album_key(t: &TrackItem) -> Cow<'_, str> {
    daap_album_key(
        &t.album_id,
        &t.album_name,
        &t.artist_name,
        t.is_compilation,
        &t.id,
    )
}

fn daap_album_key<'a>(
    album_id: &'a str,
    album_name: &str,
    artist_name: &str,
    is_compilation: bool,
    track_id: &str,
) -> Cow<'a, str> {
    let raw = album_id.trim();
    if !raw.is_empty() {
        return Cow::Borrowed(raw);
    }
    let basis = if !album_name.trim().is_empty() {
        format!(
            "{}::{}",
            album_name.trim().to_ascii_lowercase(),
            if is_compilation {
                "various artists".to_owned()
            } else {
                artist_name.trim().to_ascii_lowercase()
            }
        )
    } else {
        format!("single::{track_id}")
    };
    Cow::Owned(format!("daap-alb.{:016x}", fnv1a_64(&basis)))
}

fn push_album_artist(text: &mut String, song: &Song, album_artists: &HashMap<String, String>) {
    if let Some(name) = album_artists.get(song.id()) {
        text.push(' ');
        text.push_str(name);
    }
}

/// The artists matching by their own name or by an artist name on their songs, closest first.
fn rank_artists<'a>(
    query: &mut LibraryQuery,
    artists: &'a [LockupItem],
    songs: Option<&SongList>,
) -> Vec<&'a LockupItem> {
    let mut song_names: HashMap<Cow<str>, HashSet<&str>> = HashMap::new();
    for song in songs.into_iter().flat_map(SongList::iter) {
        let names = song_names.entry(song_artist_key(song)).or_default();
        names.insert(song.artist_name());
    }
    query.rank_by_name(artists.iter().map(|artist| {
        let mut names = vec![artist.title.as_str()];
        names.extend(song_names.get(artist.id.as_str()).into_iter().flatten());
        (artist, names)
    }))
}

fn song_artist_key<'a>(song: Song<'a>) -> Cow<'a, str> {
    let raw = song.artist_id().trim();
    if !raw.is_empty() {
        return Cow::Borrowed(raw);
    }
    let basis = song.artist_name().trim().to_ascii_lowercase();
    Cow::Owned(format!("daap-art.{:016x}", fnv1a_64(&basis)))
}

fn fill_album_metadata_from_songs(items: &mut [LockupItem], songs: &SongList) {
    let mut wanted: HashMap<String, usize> = HashMap::new();
    let mut fill_date: HashSet<usize> = HashSet::new();
    for (idx, item) in items.iter().enumerate() {
        let needs_date = item.date_added_unix == 0;
        if item.kind != "library-albums"
            || (!item.subtitle.is_empty()
                && !item.artwork_url.is_empty()
                && !item.bg_color.is_empty()
                && !needs_date)
        {
            continue;
        }
        if needs_date {
            fill_date.insert(idx);
        }
        if !item.id.is_empty() {
            wanted.entry(item.id.clone()).or_insert(idx);
        }
        if !item.catalog_id.is_empty() {
            wanted.entry(item.catalog_id.clone()).or_insert(idx);
        }
    }
    if wanted.is_empty() {
        return;
    }
    for song in songs.iter() {
        let idx = (!song.album_id().is_empty())
            .then(|| wanted.get(song.album_id()).copied())
            .flatten()
            .or_else(|| wanted.get(song_album_key(song).as_ref()).copied());
        let Some(idx) = idx else {
            continue;
        };
        let item = &mut items[idx];
        if item.subtitle.is_empty() {
            item.subtitle = song.artist_name().to_owned();
        }
        if item.artwork_url.is_empty() {
            item.artwork_url = song.artwork_url().to_owned();
        }
        if item.bg_color.is_empty()
            && let Some(bg) = song.artwork_colors().next()
        {
            item.bg_color = bg.to_owned();
        }
        if fill_date.contains(&idx) && song.date_added_unix() > item.date_added_unix {
            item.date_added_unix = song.date_added_unix();
        }
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

pub(crate) fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    let tmp = path.with_extension("json.tmp");
    let write = || -> std::io::Result<()> {
        let mut file = std::io::BufWriter::with_capacity(1 << 16, std::fs::File::create(&tmp)?);
        serde_json::to_writer(&mut file, value)?;
        file.flush()
    };
    if write().is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_base(tag: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!(
            "amuseic-lib-store-{tag}-{}-{unique}",
            std::process::id()
        ))
    }

    fn sample_track(id: &str) -> TrackItem {
        TrackItem {
            id: id.into(),
            title: format!("Track {id}"),
            artist_name: "Daft Punk".into(),
            album_name: "Discovery".into(),
            ..Default::default()
        }
    }

    fn sample_lockup(id: &str, kind: &str) -> LockupItem {
        LockupItem {
            id: id.into(),
            kind: kind.into(),
            title: format!("Item {id}"),
            subtitle: "Daft Punk".into(),
            ..Default::default()
        }
    }

    fn seed_complete_store(base: &Path, now: u64) -> (LibraryStore, LibraryProbeSnapshot) {
        let store = LibraryStore::new(Some(base.to_path_buf()));
        store.save_songs_shared(Arc::new(
            ["i.1", "i.2"].map(sample_track).into_iter().collect(),
        ));
        store.save_albums(vec![sample_lockup("l.1", "library-albums")]);
        store.save_artists(vec![LockupItem {
            title: "Daft Punk".into(),
            ..sample_lockup("r.1", "library-artists")
        }]);
        store.save_playlists(vec![sample_lockup("p.1", "library-playlists")]);
        store.save_made_for_you(vec![sample_lockup("p.mfy1", "library-playlists")]);
        store.save_recently_added(vec![sample_lockup("l.1", "library-albums")]);
        store.save_music_videos(
            vec![sample_lockup("i.mv1", "library-music-videos")],
            vec![sample_track("i.mv1")],
        );
        let probe = LibraryProbeSnapshot {
            songs_total: Some(2),
            albums_total: Some(1),
            artists_total: Some(1),
            music_videos_total: Some(1),
            recent_top_ids: vec!["l.1".into()],
            playlist_fingerprints: vec![
                ("p.1".into(), "2026-12-01T00:00:00Z".into()),
                ("p.2".into(), "2026-12-01T00:00:00Z".into()),
            ],
        };
        store.record_probe_commit(&probe, "en-GB", now, true);
        (store, probe)
    }

    #[test]
    fn round_trip_persists_all_partitions() {
        let base = temp_base("roundtrip");
        let now = 1_750_000_000;
        let (_store, probe) = seed_complete_store(&base, now);

        let reloaded = LibraryStore::new(Some(base.clone()));
        assert!(reloaded.load_from_disk_if_needed());
        assert_eq!(reloaded.songs_all().unwrap().len(), 2);
        assert_eq!(reloaded.albums_page().unwrap().shelves[0].items.len(), 1);
        assert_eq!(reloaded.artists_page().unwrap().shelves[0].items.len(), 1);
        assert_eq!(reloaded.playlists_page().unwrap().shelves[0].items.len(), 1);
        assert_eq!(
            reloaded.made_for_you_page().unwrap().shelves[0].items.len(),
            1
        );
        assert_eq!(
            reloaded.recently_added_page().unwrap().shelves[0]
                .items
                .len(),
            1
        );
        assert_eq!(reloaded.music_videos_page().unwrap().tracks.len(), 1);
        assert!(
            reloaded
                .collections_needing_sync(&probe, "en-GB", now + 60, false)
                .is_empty()
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn probe_detects_remote_deletion_via_total() {
        let base = temp_base("delete-total");
        let now = 1_750_000_000;
        let (store, mut probe) = seed_complete_store(&base, now);

        probe.songs_total = Some(1);
        let needed = store.collections_needing_sync(&probe, "en-GB", now + 120, false);
        assert!(needed.contains(&LibraryCollection::Songs));
        assert!(needed.contains(&LibraryCollection::RecentlyAdded));
        assert!(!needed.contains(&LibraryCollection::Playlists));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn recent_top_ids_follow_the_saved_list_not_the_last_probe() {
        let base = temp_base("recent-baseline");
        let now = 1_750_000_000;
        let (store, _) = seed_complete_store(&base, now);

        store.save_recently_added(vec![
            sample_lockup("l.new", "library-albums"),
            sample_lockup("l.1", "library-albums"),
        ]);
        assert_eq!(store.recent_top_ids(), vec!["l.new", "l.1"]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn probe_detects_same_total_swap_via_recently_added() {
        let base = temp_base("swap-recent");
        let now = 1_750_000_000;
        let (store, mut probe) = seed_complete_store(&base, now);

        probe.recent_top_ids = vec!["l.2".into()];
        let needed = store.collections_needing_sync(&probe, "en-GB", now + 120, false);
        assert!(needed.contains(&LibraryCollection::RecentlyAdded));
        assert!(needed.contains(&LibraryCollection::Albums));
        assert!(needed.contains(&LibraryCollection::Artists));
        assert!(needed.contains(&LibraryCollection::Songs));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn probe_detects_playlist_edit_and_ttl_expiry() {
        let base = temp_base("playlist-ttl");
        let now = 1_750_000_000;
        let (store, mut probe) = seed_complete_store(&base, now);

        probe.playlist_fingerprints = vec![
            ("p.1".into(), "2026-12-02T10:00:00Z".into()),
            ("p.2".into(), "2026-12-01T00:00:00Z".into()),
        ];
        let needed = store.collections_needing_sync(&probe, "en-GB", now + 120, false);
        assert_eq!(
            needed,
            vec![LibraryCollection::Playlists, LibraryCollection::MadeForYou]
        );

        let expired = store.collections_needing_sync(
            &probe,
            "en-GB",
            now + FULL_RECONCILE_TTL_SECS + 1,
            false,
        );
        assert_eq!(expired, LibraryCollection::ALL.to_vec());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn detail_cache_persists_and_invalidates_changed_playlists_only() {
        let base = temp_base("detail-cache");
        let now = 1_750_000_000;
        let (store, _probe) = seed_complete_store(&base, now);

        let p1 = PageData {
            title: "Playlist 1".into(),
            ..Default::default()
        };
        let p2 = PageData {
            title: "Playlist 2".into(),
            ..Default::default()
        };
        store.save_detail(LibraryDetailKind::Playlist, "p.1", "en-GB", p1);
        store.save_detail(LibraryDetailKind::Playlist, "p.2", "en-GB", p2);

        let reloaded = LibraryStore::new(Some(base.clone()));
        assert_eq!(
            reloaded
                .get_detail(LibraryDetailKind::Playlist, "p.1", "en-GB")
                .unwrap()
                .title,
            "Playlist 1"
        );
        assert!(
            reloaded
                .get_detail(LibraryDetailKind::Playlist, "p.1", "id-ID")
                .is_none()
        );

        let changed = store.invalidate_changed_playlist_details(&[
            ("p.1".into(), "2026-12-03T00:00:00Z".into()),
            ("p.2".into(), "2026-12-01T00:00:00Z".into()),
        ]);
        assert_eq!(changed, vec!["p.1".to_owned()]);
        assert!(
            store
                .get_detail(LibraryDetailKind::Playlist, "p.1", "en-GB")
                .is_none()
        );
        assert!(
            store
                .get_detail(LibraryDetailKind::Playlist, "p.2", "en-GB")
                .is_some()
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn synced_collections_drop_their_detail_pages_even_when_others_failed() {
        let base = temp_base("synced-details");
        let store = LibraryStore::new(Some(base.clone()));
        for (kind, id) in [
            (LibraryDetailKind::Album, "l.1"),
            (LibraryDetailKind::Artist, "r.1"),
            (LibraryDetailKind::Playlist, "p.1"),
            (LibraryDetailKind::PlaylistFolder, "p.f1"),
        ] {
            store.save_detail(kind, id, "en-GB", PageData::default());
        }

        // Songs failed, so only Albums is reported as synced.
        store.invalidate_details_after_sync(&[LibraryCollection::Albums], &[], false);

        let reloaded = LibraryStore::new(Some(base.clone()));
        for s in [&store, &reloaded] {
            assert!(
                s.get_detail(LibraryDetailKind::Album, "l.1", "en-GB")
                    .is_none()
            );
            assert!(
                s.get_detail(LibraryDetailKind::Artist, "r.1", "en-GB")
                    .is_some()
            );
            assert!(
                s.get_detail(LibraryDetailKind::Playlist, "p.1", "en-GB")
                    .is_some()
            );
        }

        store.invalidate_details_after_sync(&[LibraryCollection::Playlists], &[], true);
        assert!(
            store
                .get_detail(LibraryDetailKind::Playlist, "p.1", "en-GB")
                .is_none()
        );
        assert!(
            store
                .get_detail(LibraryDetailKind::PlaylistFolder, "p.f1", "en-GB")
                .is_none()
        );
        assert!(
            store
                .get_detail(LibraryDetailKind::Artist, "r.1", "en-GB")
                .is_some()
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn albums_page_fills_missing_artist_and_artwork_from_songs() {
        let base = temp_base("album-fallback");
        let store = LibraryStore::new(Some(base.clone()));
        let mut album = sample_lockup("l.RTexEG7", "library-albums");
        album.subtitle.clear();
        album.artwork_url.clear();
        store.save_albums(vec![album]);

        let mut track = sample_track("i.1");
        track.album_id = "l.RTexEG7".into();
        track.album_name = "Eusa Kills".into();
        track.artist_name = "The Dead C".into();
        track.artwork_url =
            "https://store-033.blobstore.apple.com/eusa/image?X-Amz-Signature=x".into();
        store.save_songs_shared(Arc::new([track].into_iter().collect()));

        let reloaded = LibraryStore::new(Some(base.clone()));
        assert!(reloaded.load_from_disk_if_needed());
        let page = reloaded.albums_page().unwrap();
        let item = &page.shelves[0].items[0];
        assert_eq!(item.subtitle, "The Dead C");
        assert_eq!(
            item.artwork_url,
            "https://store-033.blobstore.apple.com/eusa/image?X-Amz-Signature=x"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    fn signed_cover(name: &str) -> String {
        format!(
            "https://blob/{name}?X-Amz-Date=20261223T100000Z&X-Amz-Expires=86400&X-Amz-Signature=x"
        )
    }

    /// Stores album `l.1` with one song per cover; song `n` has catalog ID `10n`.
    fn store_with_album_covers(base: &Path, album_art: &str, song_art: &[&str]) -> LibraryStore {
        let store = LibraryStore::new(Some(base.to_path_buf()));
        let mut album = sample_lockup("l.1", "library-albums");
        album.artwork_url = album_art.into();
        album.bg_color = String::new();
        store.save_albums(vec![album.clone()]);
        store.save_recently_added(vec![album]);
        let songs = song_art.iter().enumerate().map(|(n, art)| {
            let mut track = sample_track(&format!("i.{n}"));
            track.catalog_id = format!("10{n}");
            track.album_id = "l.1".into();
            track.artwork_url = (*art).to_owned();
            track
        });
        store.save_songs_shared(Arc::new(songs.collect()));
        store
    }

    fn album_and_song_covers(store: &LibraryStore) -> (String, Vec<String>) {
        let album = store.read_albums().unwrap().remove(0).artwork_url;
        let songs = store.songs_all().unwrap();
        (
            album,
            songs.iter().map(|t| t.artwork_url().to_owned()).collect(),
        )
    }

    #[test]
    fn catalog_covers_do_not_replace_uploaded_covers() {
        let base = temp_base("catalog-vs-upload");
        let upload = signed_cover("mine");
        let store = store_with_album_covers(&base, &upload, &[&upload, &upload]);

        let catalog = ("catalog.webp".to_owned(), vec!["#4d6586".to_owned()]);
        store.apply_hydrated_album_artworks(&HashMap::from([("100".to_owned(), catalog)]));

        assert_eq!(
            album_and_song_covers(&store),
            (upload.clone(), vec![upload.clone(), upload])
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn uploaded_cover_lost_to_a_catalog_one_is_restored() {
        let base = temp_base("restore-upload");
        let (upload, renewed) = (signed_cover("mine"), signed_cover("renewed"));
        let store = store_with_album_covers(&base, "catalog.webp", &["catalog.webp", &upload]);

        assert_eq!(
            store.uploaded_albums_needing_artwork(1_798_024_441),
            ["l.1"]
        );
        let update = |art: &str| HashMap::from([("l.1".to_owned(), (art.to_owned(), Vec::new()))]);
        assert!(store.apply_hydrated_album_artworks(&update(&renewed)));

        assert_eq!(
            album_and_song_covers(&store),
            (renewed.clone(), vec![renewed.clone(), renewed])
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn song_tags_are_stored_until_a_sync_removes_them() {
        let base = temp_base("song-tags");
        let store = LibraryStore::new(Some(base.clone()));
        assert!(store.song_tags_need_heal());
        store.record_daap_commit(1, None, None, "en", 1, false);
        assert!(store.song_tags_need_heal());
        store.record_daap_commit(2, None, None, "en", 1, true);
        assert!(!store.song_tags_need_heal());
        store.record_daap_commit(3, None, None, "en", 1, false);
        assert!(!store.song_tags_need_heal());

        let tags = ["a", "b", "c"].map(str::to_owned);
        store.save_song_tags([(1, &tags[0]), (2, &tags[1])], &[], true);
        store.save_song_tags([(3, &tags[2])], &[1], false);
        let stored = |store: &LibraryStore| store.song_tags::<String>(&[1, 2, 3]);
        let expected = HashMap::from([(2, "b".to_owned()), (3, "c".to_owned())]);
        assert_eq!(stored(&store), expected);
        assert_eq!(stored(&LibraryStore::new(Some(base.clone()))), expected);

        store.save_song_tags([(1, &tags[0])], &[], true);
        assert_eq!(stored(&store), HashMap::from([(1, "a".to_owned())]));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn saved_lyrics_last_until_a_sync_brings_other_ones() {
        let base = temp_base("song-lyrics");
        let store = LibraryStore::new(Some(base.clone()));
        let lyrics = |token: &str, text: Option<&str>| {
            Some(StoredLyrics {
                token: token.into(),
                text: text.map(str::to_owned),
            })
        };
        store.save_lyrics_tokens(&[(1, "t1"), (2, ""), (3, "t3")], &[], true);
        assert_eq!(store.song_lyrics(1), lyrics("t1", None));
        assert_eq!(store.song_lyrics(2), None);

        store.save_song_lyrics(1, "t1", "Words");
        store.save_lyrics_tokens(&[(1, "t1")], &[3], false);
        assert_eq!(store.song_lyrics(1), lyrics("t1", Some("Words")));
        assert_eq!(store.song_lyrics(3), None);

        store.save_song_lyrics(1, "", "Edited");
        assert_eq!(store.song_lyrics(1), lyrics("", Some("Edited")));
        store.save_lyrics_tokens(&[(1, "t2")], &[], false);
        assert_eq!(store.song_lyrics(1), lyrics("t2", Some("Edited")));
        store.save_lyrics_tokens(&[(1, "t3")], &[], false);
        assert_eq!(store.song_lyrics(1), lyrics("t3", None));

        store.save_song_lyrics(1, "", "");
        assert_eq!(store.song_lyrics(1), None);
        store.save_lyrics_tokens(&[(4, "t4")], &[], false);
        store.save_lyrics_tokens(&[(1, "t1")], &[], true);
        assert_eq!(store.song_lyrics(4), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_new_song_cover_replaces_the_old_one_and_reaches_the_album_from_its_first_song() {
        let base = temp_base("replace-covers");
        let store = LibraryStore::new(Some(base.clone()));
        let albums = ["l.1", "l.2"].map(|id| {
            let mut album = sample_lockup(id, "library-albums");
            album.artwork_url = "old".into();
            album
        });
        store.save_albums(albums.to_vec());
        store.save_recently_added(albums.to_vec());
        let expired = "https://blob/x?X-Amz-Date=20261222T111401Z&X-Amz-Expires=86400";
        let songs = [
            (1, "i.1", "l.1", 2),
            (2, "i.2", "l.1", 1),
            (3, "i.3", "l.2", 1),
            (4, "i.4", "l.2", 2),
        ]
        .map(|(daap_id, id, album_id, number)| {
            let mut track = sample_track(id);
            track.album_id = album_id.into();
            track.track_number = number;
            track.artwork_url = if daap_id == 4 { expired } else { "old" }.into();
            (daap_id, track)
        });
        let (_, id_map) = store.apply_daap_songs_sync(songs.to_vec(), &[], true);
        store.record_daap_commit(1, Some(id_map), None, "en", 1, true);
        assert_eq!(store.songs_with_expiring_artwork(1_798_024_441), [4]);

        let cover = |url: &str| (url.to_owned(), String::new());
        let covers = HashMap::from([(2, cover("first")), (4, cover("second")), (9, cover("x"))]);
        assert!(store.replace_song_artworks(&covers));
        let songs = store.songs_all().unwrap();
        let art = |id: &str| {
            let song = songs.iter().find(|song| song.id() == id).unwrap();
            song.artwork_url().to_owned()
        };
        assert_eq!(
            ["i.1", "i.2", "i.3", "i.4"].map(art),
            ["old", "first", "old", "second"]
        );
        for page in [store.albums_page(), store.recently_added_page()] {
            for item in &page.unwrap().shelves[0].items {
                let expected = if item.id == "l.1" { "first" } else { "old" };
                assert_eq!(item.artwork_url, expected, "{}", item.id);
            }
        }
        assert!(!store.replace_song_artworks(&HashMap::from([(9, cover("x"))])));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_expiring_custom_cover_is_not_replaced_by_the_catalog_one() {
        let base = temp_base("keep-custom-cover");
        let store = LibraryStore::new(Some(base.clone()));
        let custom = "https://store-033.blobstore.apple.com/a/image?X-Amz-Date=20261222T111401Z&X-Amz-Expires=86400&X-Amz-Signature=x";
        let mut album = sample_lockup("l.1", "library-albums");
        album.artwork_url = custom.into();
        store.save_albums(vec![album]);
        let mut song = sample_track("i.1");
        song.album_id = "l.1".into();
        song.catalog_id = "1001".into();
        song.artwork_url = custom.into();
        store.save_songs_shared(Arc::new([song].into_iter().collect()));

        let catalog = "https://is1-ssl.mzstatic.com/a.webp".to_owned();
        for id in ["l.1", "1001"] {
            let updates = HashMap::from([(id.to_owned(), (catalog.clone(), Vec::new()))]);
            store.apply_hydrated_album_artworks(&updates);
            let songs = store.songs_all().unwrap();
            assert_eq!(songs.get(0).unwrap().artwork_url(), custom, "song by {id}");
            let page = store.albums_page().unwrap();
            assert_eq!(
                page.shelves[0].items[0].artwork_url, custom,
                "album by {id}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn renewing_an_album_cover_leaves_songs_with_a_catalog_cover_alone() {
        let base = temp_base("mixed-covers");
        let (upload, renewed) = (signed_cover("mine"), signed_cover("renewed"));
        let store = store_with_album_covers(&base, &upload, &[&upload, "catalog.webp"]);

        let update = HashMap::from([("l.1".to_owned(), (renewed.clone(), Vec::new()))]);
        assert!(store.apply_hydrated_album_artworks(&update));

        assert_eq!(
            album_and_song_covers(&store),
            (renewed.clone(), vec![renewed, "catalog.webp".to_owned()])
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn uploaded_album_covers_are_filled_and_renewed() {
        let base = temp_base("upload-covers");
        let store = LibraryStore::new(Some(base.clone()));
        let signed = |name: &str, date: &str| {
            format!("https://blob/{name}?X-Amz-Date={date}&X-Amz-Expires=86400&X-Amz-Signature=x")
        };
        let now = 1_798_024_441; // 2026-12-23T11:14:01Z
        let covers = [
            ("l.new", String::new()),
            ("l.expired", signed("old", "20261222T111401Z")),
            ("l.fresh", signed("fresh", "20261223T100000Z")),
            (
                "l.catalog",
                "https://is1-ssl.mzstatic.com/a.webp".to_owned(),
            ),
        ];
        let albums: Vec<LockupItem> = covers
            .iter()
            .map(|(id, art)| {
                let mut album = sample_lockup(id, "library-albums");
                album.artwork_url = art.clone();
                album
            })
            .collect();
        store.save_albums(albums.clone());
        store.save_recently_added(albums);
        let songs = [
            ("i.1", "l.new", String::new()),
            ("i.2", "l.new", String::new()),
            ("i.3", "l.expired", signed("old", "20261222T111401Z")),
            (
                "i.4",
                "l.catalog",
                "https://is1-ssl.mzstatic.com/a.webp".to_owned(),
            ),
        ]
        .map(|(id, album_id, art)| {
            let mut track = sample_track(id);
            track.album_id = album_id.into();
            track.artwork_url = art;
            track
        });
        store.save_songs_shared(Arc::new(songs.into_iter().collect()));

        let mut needing = store.uploaded_albums_needing_artwork(now);
        needing.sort();
        assert_eq!(needing, ["l.expired", "l.new"]);

        let updates = [
            ("l.new", "new-album"),
            ("l.expired", "renewed"),
            ("l.catalog", "unwanted"),
        ]
        .map(|(id, art)| (id.to_owned(), (art.to_owned(), Vec::new())))
        .into_iter()
        .collect();
        assert!(store.apply_hydrated_album_artworks(&updates));

        let reloaded = LibraryStore::new(Some(base.clone()));
        assert!(reloaded.load_from_disk_if_needed());
        let song_art: Vec<String> = reloaded
            .songs_all()
            .unwrap()
            .iter()
            .map(|t| t.artwork_url().to_owned())
            .collect();
        assert_eq!(
            song_art,
            [
                "new-album",
                "new-album",
                "renewed",
                "https://is1-ssl.mzstatic.com/a.webp"
            ]
        );
        let expected = [
            "new-album".to_owned(),
            "renewed".to_owned(),
            signed("fresh", "20261223T100000Z"),
            "https://is1-ssl.mzstatic.com/a.webp".to_owned(),
        ];
        for page in [
            reloaded.albums_page().unwrap(),
            reloaded.recently_added_page().unwrap(),
        ] {
            let art: HashMap<&str, &str> = page
                .shelves
                .iter()
                .flat_map(|s| &s.items)
                .map(|i| (i.id.as_str(), i.artwork_url.as_str()))
                .collect();
            let by_id: HashMap<&str, &str> = [
                ("l.new", expected[0].as_str()),
                ("l.expired", expected[1].as_str()),
                ("l.fresh", expected[2].as_str()),
                ("l.catalog", expected[3].as_str()),
            ]
            .into_iter()
            .collect();
            assert_eq!(art, by_id);
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_search_filters_cached_collections() {
        let base = temp_base("local-search");
        let empty = LibraryStore::new(Some(base.clone()));
        assert!(empty.search_local("daft").is_none());

        let (store, _probe) = seed_complete_store(&base, 1_750_000_000);
        let page = store.search_local("daft discovery").unwrap();
        assert_eq!(page.shelves.len(), 1);
        assert_eq!(page.shelves[0].id, "library-search-songs");
        assert_eq!(page.shelves[0].tracks.len(), 2);

        let broad = store.search_local("daft").unwrap();
        assert_eq!(broad.shelves.len(), 5);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_search_matches_skipped_letters() {
        let base = temp_base("local-search-fuzzy");
        let (store, _probe) = seed_complete_store(&base, 1_750_000_000);
        let page = store.search_local("dfpnk").unwrap();
        assert_eq!(page.shelves[0].id, "library-search-songs");
        assert_eq!(page.shelves[0].tracks.len(), 2);

        let _ = std::fs::remove_dir_all(&base);
    }

    fn search_song_titles(store: &LibraryStore, term: &str) -> Vec<String> {
        let page = store.search_local(term).unwrap();
        page.shelves
            .iter()
            .find(|shelf| shelf.id == "library-search-songs")
            .map(|shelf| shelf.tracks.iter().map(|t| t.title.clone()).collect())
            .unwrap_or_default()
    }

    fn store_with_titles(tag: &str, titles: &[&str]) -> (LibraryStore, PathBuf) {
        let base = temp_base(tag);
        let store = LibraryStore::new(Some(base.clone()));
        store.save_songs_shared(Arc::new(
            titles
                .iter()
                .enumerate()
                .map(|(i, title)| TrackItem {
                    id: format!("i.{i}"),
                    title: (*title).into(),
                    ..Default::default()
                })
                .collect(),
        ));
        (store, base)
    }

    #[test]
    fn local_search_keeps_only_the_best_matches() {
        let mut titles = vec!["Gloves"; SEARCH_RESULT_LIMIT + 50];
        titles.push("Love");
        let (store, base) = store_with_titles("search-limit", &titles);
        let found = search_song_titles(&store, "love");
        assert_eq!(found.len(), SEARCH_RESULT_LIMIT);
        assert_eq!(found[0], "Love");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_search_ignores_accents() {
        let (store, base) = store_with_titles("local-search-accents", &["Déjà Vu", "Halo"]);
        assert_eq!(search_song_titles(&store, "deja vu"), ["Déjà Vu"]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_search_ranks_closest_match_first() {
        let (store, base) = store_with_titles("local-search-rank", &["Spunky", "Punk"]);
        assert_eq!(search_song_titles(&store, "punk"), ["Punk", "Spunky"]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_search_drops_scattered_matches() {
        let (store, base) = store_with_titles(
            "local-search-scattered",
            &[
                "Also Frightened Animal Collective Live At Arena",
                "Accelera 1 & 2 Autechre Cavity Job",
            ],
        );
        assert_eq!(
            search_song_titles(&store, "accel"),
            ["Accelera 1 & 2 Autechre Cavity Job"]
        );
        assert_eq!(
            search_song_titles(&store, "accelarea"),
            ["Accelera 1 & 2 Autechre Cavity Job"]
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_search_tolerates_typos() {
        let (store, base) = store_with_titles(
            "local-search-typos",
            &["Aerodynamic", "Digital Love", "One More Time"],
        );
        assert_eq!(search_song_titles(&store, "aerodinamic"), ["Aerodynamic"]);
        assert_eq!(search_song_titles(&store, "digtial"), ["Digital Love"]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_search_ranks_exact_spelling_above_typos() {
        let (store, base) =
            store_with_titles("local-search-typo-rank", &["Verdis Quo", "Veridis Quo"]);
        assert_eq!(
            search_song_titles(&store, "veridis"),
            ["Veridis Quo", "Verdis Quo"]
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_search_skips_typos_in_short_words() {
        let (store, base) = store_with_titles("local-search-short", &["Car"]);
        assert!(search_song_titles(&store, "cat").is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn clear_all_removes_disk_and_memory() {
        let base = temp_base("clear");
        let now = 1_750_000_000;
        let (store, _probe) = seed_complete_store(&base, now);
        assert!(store.cache_dir().unwrap().exists());

        store.hide_item("i.1");
        store.clear_all();
        assert!(store.hide_item("i.1"));
        assert!(!store.cache_dir().unwrap().exists());
        assert!(store.songs_all().is_none());
        assert!(store.albums_page().is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    fn song_ids(store: &LibraryStore) -> Vec<String> {
        let (tracks, _) = store
            .songs_window(0, 1000, SongSort::default())
            .expect("songs are saved");
        tracks.into_iter().map(|t| t.id).collect()
    }

    fn daap_track(id: &str, title: &str) -> TrackItem {
        TrackItem {
            title: title.into(),
            ..sample_track(id)
        }
    }

    #[test]
    fn songs_window_returns_the_requested_range() {
        let store = LibraryStore::new(None);
        assert!(store.songs_window(0, 2, SongSort::default()).is_none());
        store.save_songs_shared(Arc::new(
            ["i.0", "i.1", "i.2"]
                .map(sample_track)
                .into_iter()
                .collect(),
        ));
        assert_eq!(
            store.songs_window(1, 5, SongSort::default()).unwrap(),
            (vec![sample_track("i.1"), sample_track("i.2")], 2)
        );
        assert_eq!(
            store.songs_window(3, 5, SongSort::default()).unwrap(),
            (Vec::new(), 0)
        );
    }

    #[test]
    fn songs_window_sorts_the_whole_library() {
        let store = LibraryStore::new(None);
        let song = |id: &str, title: &str, artist: &str, album: &str, ms, added| TrackItem {
            title: title.into(),
            artist_name: artist.into(),
            album_name: album.into(),
            duration_ms: ms,
            date_added_unix: added,
            ..sample_track(id)
        };
        store.save_songs_shared(Arc::new(
            [
                song("i.1", "b", "Z", "m", 30, 100),
                song("i.2", "C", "y", "M", 10, 300),
                song("i.3", "a", "x", "n", 20, 200),
                song("i.4", "D", "x", "l", 40, 300),
            ]
            .into_iter()
            .collect(),
        ));
        for (key, ascending, expected) in [
            ("title", true, ["i.3", "i.1", "i.2", "i.4"]),
            ("title", false, ["i.4", "i.2", "i.1", "i.3"]),
            ("artist", true, ["i.3", "i.4", "i.2", "i.1"]),
            ("album", false, ["i.3", "i.1", "i.2", "i.4"]),
            ("time", true, ["i.2", "i.3", "i.1", "i.4"]),
            ("dateAdded", false, ["i.4", "i.2", "i.3", "i.1"]),
        ] {
            let sort = SongSort::parse(key, ascending).unwrap();
            let ids: Vec<String> = [0, 2]
                .into_iter()
                .flat_map(|offset| store.songs_window(offset, 2, sort).unwrap().0)
                .map(|song| song.id)
                .collect();
            assert_eq!(ids, expected, "{key} ascending={ascending}");
        }
        assert!(SongSort::parse("default", true).is_none());
    }

    #[test]
    fn hidden_songs_do_not_leave_gaps_in_songs_windows() {
        let base = temp_base("songs-window-hidden");
        let store = LibraryStore::new(Some(base.clone()));
        let songs = ["i.1", "i.2", "i.3", "i.4"].map(sample_track);
        store.save_songs_shared(Arc::new(songs.into_iter().collect()));
        store.hide_item("i.2");
        let window = |offset| {
            let (songs, count) = store.songs_window(offset, 2, SongSort::default()).unwrap();
            let ids: Vec<String> = songs.into_iter().map(|song| song.id).collect();
            (ids, count)
        };
        assert_eq!(window(0), (vec!["i.1".into(), "i.3".into()], 2));
        assert_eq!(window(2), (vec!["i.4".into()], 1));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn removing_a_song_or_its_album_is_saved_to_disk() {
        let base = temp_base("remove-songs");
        let store = LibraryStore::new(Some(base.clone()));
        let on_album = TrackItem {
            album_id: "l.album".into(),
            ..sample_track("i.1")
        };
        let by_catalog_id = TrackItem {
            catalog_id: "555".into(),
            ..sample_track("i.2")
        };
        store.save_songs_shared(Arc::new(
            [
                sample_track("i.0"),
                on_album,
                by_catalog_id,
                sample_track("i.3"),
            ]
            .into_iter()
            .collect(),
        ));

        store.remove_item_locally("l.album");
        store.remove_item_locally("555");
        store.remove_item_locally("i.3");
        store.remove_item_locally("missing");

        assert_eq!(song_ids(&store), ["i.0"]);
        assert_eq!(song_ids(&LibraryStore::new(Some(base.clone()))), ["i.0"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn only_a_synced_library_lacks_an_album() {
        let store = LibraryStore::new(None);
        let lacks = |id| store.lacks_page(LibraryDetailKind::Album, id, "en");
        assert!(!lacks("l.gone"));
        store.save_songs_shared(Arc::new(
            [TrackItem {
                album_id: "l.1".into(),
                ..sample_track("i.1")
            }]
            .into_iter()
            .collect(),
        ));
        assert!(!lacks("l.1"));
        assert!(lacks("l.gone"));
        store.save_detail(
            LibraryDetailKind::Album,
            "l.gone",
            "en",
            PageData {
                title: "Saved".into(),
                ..Default::default()
            },
        );
        assert!(!lacks("l.gone"));
    }

    #[test]
    fn a_hidden_item_leaves_the_pages_until_it_is_shown_again() {
        let base = temp_base("hidden");
        let store = store_with_album_covers(&base, "a.webp", &["a.webp", "a.webp"]);
        let shown = || {
            let items = |page: Option<PageData>| -> usize {
                page.unwrap().shelves.iter().map(|s| s.items.len()).sum()
            };
            (
                items(store.recently_added_page()),
                items(store.albums_page()),
                store
                    .songs_window(0, 10, SongSort::default())
                    .unwrap()
                    .0
                    .len(),
                store
                    .local_album_detail("l.1")
                    .map(|page| page.tracks.len()),
            )
        };

        assert!(store.hide_item("l.1"));
        assert!(!store.hide_item("l.1"));
        assert_eq!(shown(), (0, 0, 0, None));
        store.show_item("l.1");
        assert_eq!(shown(), (1, 1, 2, Some(2)));

        store.hide_item("100");
        assert_eq!(shown(), (1, 1, 1, Some(1)));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_deleted_song_leaves_cached_playlist_pages() {
        let base = temp_base("deleted-playlist-song");
        let store = LibraryStore::new(Some(base.clone()));
        let song = |id: &str, catalog_id: &str| TrackItem {
            id: id.into(),
            catalog_id: catalog_id.into(),
            title: id.into(),
            kind: "library-songs".into(),
            in_library: true,
            ..Default::default()
        };
        let songs = [song("i.1", "11"), song("i.2", "22")];
        store.apply_daap_songs_sync(
            songs
                .iter()
                .cloned()
                .zip(1..)
                .map(|(s, n)| (n, s))
                .collect(),
            &[],
            true,
        );
        for id in ["p.1", "p.2"] {
            let page = PageData {
                title: id.into(),
                tracks: songs.to_vec(),
                ..Default::default()
            };
            store.save_detail(LibraryDetailKind::Playlist, id, "en-GB", page);
        }
        let saved = |id: &str| {
            store
                .get_detail(LibraryDetailKind::Playlist, id, "en-GB")
                .unwrap()
        };
        let ids =
            |tracks: Vec<TrackItem>| -> Vec<String> { tracks.into_iter().map(|t| t.id).collect() };

        store.hide_item("i.1");
        assert_eq!(
            ids(store.without_hidden_songs(saved("p.1").tracks)),
            ["i.2"]
        );
        store.show_item("i.1");
        assert_eq!(
            ids(store.without_hidden_songs(saved("p.1").tracks)),
            ["i.1", "i.2"]
        );

        let removals = store.removals();
        store.remove_item_locally("i.1");
        assert_ne!(store.removals(), removals);
        for id in ["p.1", "p.2"] {
            assert_eq!(saved(id).title, id);
            assert_eq!(ids(saved(id).tracks), ["i.2"]);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_hidden_item_leaves_its_folder_and_tv_and_movies() {
        let base = temp_base("hidden-nested");
        let store = LibraryStore::new(Some(base.clone()));
        let lockup = |id: &str, kind: &str| LockupItem {
            id: id.into(),
            title: id.into(),
            kind: kind.into(),
            ..Default::default()
        };
        store.save_playlists(vec![LockupItem {
            children: vec![lockup("p.1", "library-playlists")],
            ..lockup("p.folder", "library-playlist-folders")
        }]);
        store.save_music_videos(vec![lockup("i.1", "music-movies")], Vec::new());

        store.hide_item("p.1");
        store.hide_item("i.1");

        let folder = store.local_playlist_folder("p.folder").unwrap();
        assert!(folder.shelves.is_empty());
        assert!(store.tv_and_movies_page().unwrap().shelves.is_empty());

        store.remove_item_locally("p.1");
        store.show_item("p.1");
        let folder = store.local_playlist_folder("p.folder").unwrap();
        assert!(folder.shelves.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_song_added_again_under_another_daap_id_is_saved_once() {
        let base = temp_base("added-again");
        let store = LibraryStore::new(Some(base.clone()));
        let songs = ["i.1", "i.2"].map(|id| daap_track(id, "old"));
        let (_, id_map) = store.apply_daap_songs_sync((1..).zip(songs).collect(), &[], true);
        store.record_daap_commit(1, Some(id_map), None, "en", 1, true);

        store.apply_daap_songs_sync(vec![(9, daap_track("i.1", "new"))], &[], false);

        let (tracks, _) = store.songs_window(0, 10, SongSort::default()).unwrap();
        let titles: Vec<_> = tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["new", "old"]);
        assert_eq!(store.find_daap_ids_for_ref("i.1"), [9]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn daap_delta_updates_songs_in_place_and_appends_new_ones() {
        let store = LibraryStore::new(None);
        let first = ["i.1", "i.2", "i.3"].map(|id| daap_track(id, "old"));
        let (_, id_map) = store.apply_daap_songs_sync((1..).zip(first).collect(), &[], true);
        store.record_daap_commit(1, Some(id_map), None, "en", 1, true);

        let delta = vec![
            (5, daap_track("i.5", "new")),
            (2, daap_track("i.2", "changed")),
            (4, daap_track("i.4", "new")),
            (5, daap_track("i.5", "newer")),
        ];
        let (_, id_map) = store.apply_daap_songs_sync(delta, &[1], false);

        let songs = store.songs_all().unwrap();
        let got: Vec<(&str, &str)> = songs.iter().map(|s| (s.id(), s.title())).collect();
        assert_eq!(
            got,
            [
                ("i.2", "changed"),
                ("i.3", "old"),
                ("i.5", "newer"),
                ("i.4", "new")
            ]
        );
        assert_eq!(id_map.get(&5).map(String::as_str), Some("i.5"));
    }

    #[test]
    fn daap_songs_sync_preserves_artwork_and_applies_deltas() {
        let base = temp_base("daap-sync");
        let store = LibraryStore::new(Some(base.clone()));

        let mut existing = sample_track("i.1");
        existing.catalog_id = "1001".into();
        existing.artwork_url = "cached-art-1.jpg".into();
        existing.album_id = "l.1".into();
        store.save_songs_shared(Arc::new([existing].into_iter().collect()));

        let mut album = sample_lockup("l.2", "library-albums");
        album.title = "Homework".into();
        album.artwork_url = "cached-album-art-2.jpg".into();
        store.save_albums(vec![album]);

        // Full DAAP snapshot updates track 1 (preserving artwork) and adds track 2 (filling art from album).
        let mut incoming_1 = sample_track("i.1");
        incoming_1.catalog_id = "1001".into();
        incoming_1.title = "One More Time".into();
        let mut incoming_2 = sample_track("i.2");
        incoming_2.album_name = "Homework".into();
        let (songs, id_map) =
            store.apply_daap_songs_sync(vec![(101, incoming_1), (102, incoming_2)], &[], true);
        assert_eq!(songs.len(), 2);
        let song = |index| songs.get(index).unwrap().to_track();
        assert_eq!(song(0).title, "One More Time");
        assert_eq!(song(0).artwork_url, "cached-art-1.jpg");
        assert_eq!(song(1).artwork_url, "cached-album-art-2.jpg");
        store.record_daap_commit(42, Some(id_map), None, "en-GB", 1_750_000_000, true);
        assert_eq!(store.daap_revision(), Some(42));

        // Incremental DAAP delta removes track 2 (daap id 102) and adds track 3.
        let incoming_3 = sample_track("i.3");
        let (songs2, id_map2) = store.apply_daap_songs_sync(vec![(103, incoming_3)], &[102], false);
        assert_eq!(songs2.len(), 2);
        assert!(songs2.iter().any(|t| t.id() == "i.1"));
        assert!(songs2.iter().any(|t| t.id() == "i.3"));
        assert!(!songs2.iter().any(|t| t.id() == "i.2"));
        store.record_daap_commit(43, Some(id_map2), None, "en-GB", 1_750_000_060, false);

        let reloaded = LibraryStore::new(Some(base.clone()));
        assert!(reloaded.load_from_disk_if_needed());
        assert_eq!(reloaded.daap_revision(), Some(43));
        assert_eq!(reloaded.songs_all().unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Two songs with Apple ids, two uploads of one album without them, and a compilation.
    fn daap_library() -> (LibraryStore, PathBuf) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let base =
            std::env::temp_dir().join(format!("amuseic-daap-derived-{}-{n}", std::process::id()));
        let store = LibraryStore::new(Some(base.clone()));
        let song = |daap_id: u32, id: &str, title: &str, artist: &str, album: &str| {
            let track = TrackItem {
                id: id.into(),
                title: title.into(),
                artist_name: artist.into(),
                album_name: album.into(),
                date_added_unix: u64::from(daap_id),
                ..Default::default()
            };
            (daap_id, track)
        };
        let mut songs = vec![
            song(1, "i.1", "Second", "Air", "Moon"),
            song(2, "i.2", "First", "Air", "Moon"),
            song(3, "daap.3", "Tape B", "Zed", "Tapes"),
            song(4, "daap.4", "Tape A", "zed ", "tapes"),
            song(5, "i.5", "Mixed", "Bee", "Hits"),
            song(6, "i.6", "Loose", "Bee", ""),
        ];
        for (index, track_number) in [(0, 2), (1, 1)] {
            let track = &mut songs[index].1;
            track.album_id = "l.moon".into();
            track.artist_id = "r.air".into();
            track.catalog_id = format!("90{index}");
            track.track_number = track_number;
            track.artwork_url = "moon.jpg".into();
        }
        songs[4].1.is_compilation = true;
        songs[4].1.is_explicit = true;
        let (_, id_map) = store.apply_daap_songs_sync(songs, &[], true);
        store.record_daap_commit(1, Some(id_map), None, "en-GB", 1_750_000_000, true);
        store.rebuild_daap_derived_collections();
        (store, base)
    }

    fn titles<T>(items: &[T], title: impl Fn(&T) -> &str) -> Vec<String> {
        items.iter().map(|item| title(item).to_owned()).collect()
    }

    #[test]
    fn rebuilding_outdated_collections_corrects_names_and_keeps_favorites() {
        let (store, base) = daap_library();
        let (mut albums, mut artists) =
            (store.read_albums().unwrap(), store.read_artists().unwrap());
        let moon = albums.iter_mut().find(|a| a.id == "l.moon").unwrap();
        moon.subtitle = "Xiu Xiu".into();
        moon.is_favorited = true;
        let air = artists.iter_mut().find(|a| a.id == "r.air").unwrap();
        air.title = "Xiu Xiu".into();
        air.is_favorited = true;
        store.save_albums(albums);
        store.save_artists(artists);
        let tags = serde_json::json!({ "artist": "Air" });
        store.save_song_tags([(1, &tags), (2, &tags)], &[], true);
        drop(store);
        rusqlite::Connection::open(base.join("library-cache/library.db"))
            .unwrap()
            .execute_batch("ALTER TABLE item_extra DROP COLUMN artist_name")
            .unwrap();

        let store = LibraryStore::new(Some(base.clone()));
        assert!(store.rebuild_outdated_collections());
        let (albums, artists) = (store.read_albums().unwrap(), store.read_artists().unwrap());
        let moon = albums.iter().find(|a| a.id == "l.moon").unwrap();
        assert_eq!((moon.subtitle.as_str(), moon.is_favorited), ("Air", true));
        let air = artists.iter().find(|a| a.id == "r.air").unwrap();
        assert_eq!((air.title.as_str(), air.is_favorited), ("Air", true));
        assert_eq!(albums.iter().filter(|a| a.is_favorited).count(), 1);
        assert!(!store.rebuild_outdated_collections());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn only_catalog_covers_ask_for_the_catalog_color() {
        let (store, base) = daap_library();
        let mut song = store.songs_by_ids(&HashSet::from(["i.1".to_owned()]));
        song[0].artwork_url = "https://is1-ssl.mzstatic.com/a.jpg".into();
        store.put_songs(&song);
        let missing = |store: &LibraryStore| {
            let albums = store.albums_missing_artwork_or_bg();
            albums.iter().any(|(id, _)| id == "l.moon")
        };
        assert!(missing(&store));

        let mut moon = store.songs_by_ids(&HashSet::from(["i.1".to_owned(), "i.2".to_owned()]));
        for song in &mut moon {
            song.artwork_url = "https://store-033.blobstore.apple.com/a/image?X-Amz-Date=x".into();
        }
        let mut albums = store.read_albums().unwrap();
        let album = albums.iter_mut().find(|a| a.id == "l.moon").unwrap();
        album.bg_color = "3f5ba0".into();
        store.with_existing_db(|db| db.save_albums(&albums));
        store.put_songs(&moon);
        assert!(!missing(&store));
        let albums = store.read_albums().unwrap();
        let album = albums.iter().find(|a| a.id == "l.moon").unwrap();
        assert_eq!(album.bg_color, "");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn daap_id_for_song_picks_one_song_and_never_an_album() {
        let (store, base) = daap_library();
        assert_eq!(store.daap_id_for_song("i.2"), Some(2));
        assert_eq!(store.daap_id_for_song("901"), Some(2));
        assert_eq!(store.daap_id_for_song("daap.4"), Some(4));
        assert_eq!(store.daap_id_for_song("l.moon"), None);
        assert_eq!(store.daap_id_for_song(""), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn daap_songs_are_grouped_into_albums_and_artists() {
        let (store, base) = daap_library();

        let albums = store.albums_page().unwrap().shelves.remove(0).items;
        let shown: Vec<_> = albums
            .iter()
            .map(|a| (a.title.as_str(), a.subtitle.as_str(), a.date_added_unix))
            .collect();
        assert_eq!(
            shown,
            [
                ("Hits", "Various Artists", 5),
                ("Loose", "Bee", 6),
                ("Moon", "Air", 2),
                ("Tapes", "Zed", 4),
            ]
        );
        assert!(albums[0].is_compilation && albums[0].is_explicit);
        assert_eq!(albums[2].id, "l.moon");
        assert_eq!(albums[2].artwork_url, "moon.jpg");

        let artists = store.artists_page().unwrap().shelves.remove(0).items;
        assert_eq!(titles(&artists, |a| &a.title), ["Air", "Bee", "Zed"]);
        assert_eq!(artists[0].id, "r.air");

        let recent = store.recently_added_page().unwrap().shelves.remove(0).items;
        assert_eq!(
            titles(&recent, |a| &a.title),
            ["Loose", "Hits", "Tapes", "Moon"]
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_song_is_found_by_library_or_catalog_id() {
        let (store, base) = daap_library();
        let title = |id| store.song(id).map(|song| song.title);
        assert_eq!(title("i.1").as_deref(), Some("Second"));
        assert_eq!(title("901").as_deref(), Some("First"));
        assert_eq!(title("daap.3").as_deref(), Some("Tape B"));
        for unknown in ["i.none", "999", "0", "", "l.moon"] {
            assert_eq!(title(unknown), None, "{unknown}");
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn songs_are_found_by_their_exact_title() {
        let (store, base) = daap_library();
        let ids = |title| titles(&store.songs_titled(title), |t| &t.id);
        assert_eq!(ids("Second"), ["i.1"]);
        assert!(ids("Sec").is_empty());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn playlists_fill_in_songs_by_library_catalog_or_sync_id() {
        let (store, base) = daap_library();
        let track = |id: &str, catalog_id: &str| TrackItem {
            id: id.into(),
            catalog_id: catalog_id.into(),
            ..Default::default()
        };
        let fetched = vec![
            track("i.5", ""),
            track("", "901"),
            track("daap.1", ""),
            track("daap.3", "0"),
            track("i.none", "999"),
        ];
        let page = store.local_playlist_detail("p.1", fetched);
        assert_eq!(
            titles(&page.tracks, |t| &t.title),
            ["Mixed", "First", "Second", "Tape B", ""]
        );
        assert_eq!(
            titles(&page.tracks, |t| &t.id),
            ["i.5", "i.2", "i.1", "daap.3", "i.none"]
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_found_song_keeps_its_favorite_and_catalog_id() {
        let (store, base) = daap_library();
        let mut songs = store.songs_by_ids(&HashSet::from(["i.1".to_owned()]));
        songs[0].is_favorited = true;
        store.put_songs(&songs);
        for id in ["i.1", "900"] {
            let song = store.song(id).unwrap();
            assert!(song.is_favorited, "{id}");
            assert_eq!(song.catalog_id, "900");
        }
        assert!(!store.song("i.2").unwrap().is_favorited);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn detail_pages_use_only_their_own_albums() {
        let (store, base) = daap_library();
        store.update_album_bg_color("l.moon", "#102030");
        let albums = store.read_albums().unwrap();
        for album in &albums {
            let page = store.local_album_detail(&album.id).unwrap();
            assert_eq!(page.title, album.title);
            assert_eq!(page.bg_color, album.bg_color, "{}", album.title);
        }
        for artist in store.read_artists().unwrap() {
            let page = store.local_artist_detail(&artist.id).unwrap();
            let shown: Vec<_> = page.shelves.iter().flat_map(|s| &s.items).collect();
            let expected: Vec<_> = albums
                .iter()
                .filter(|a| page.tracks.iter().any(|t| track_album_key(t) == a.id))
                .map(|a| &a.id)
                .collect();
            assert_eq!(shown.iter().map(|a| &a.id).collect::<Vec<_>>(), expected);
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_new_album_color_leaves_the_other_albums_alone() {
        let (store, base) = daap_library();
        let mut expected = store.read_albums().unwrap();
        let artists = store.read_artists();
        store.update_album_bg_color("l.moon", "#102030");
        let moon = expected.iter_mut().find(|a| a.id == "l.moon").unwrap();
        moon.bg_color = "#102030".into();
        assert_eq!(store.read_albums().unwrap(), expected);
        assert_eq!(store.read_artists(), artists);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn daap_album_and_artist_pages_open_with_and_without_apple_ids() {
        let (store, base) = daap_library();
        let albums = store.albums_page().unwrap().shelves.remove(0).items;
        let artists = store.artists_page().unwrap().shelves.remove(0).items;

        let moon = store.local_album_detail("l.moon").unwrap();
        assert_eq!(titles(&moon.tracks, |t| &t.title), ["First", "Second"]);
        let tapes = store.local_album_detail(&albums[3].id).unwrap();
        assert_eq!(titles(&tapes.tracks, |t| &t.title), ["Tape A", "Tape B"]);
        assert!(store.local_album_detail("l.none").is_none());

        let air = store.local_artist_detail("r.air").unwrap();
        assert_eq!(titles(&air.tracks, |t| &t.title), ["First", "Second"]);
        let zed = store.local_artist_detail(&artists[2].id).unwrap();
        assert_eq!(titles(&zed.tracks, |t| &t.title), ["Tape A", "Tape B"]);
        assert_eq!(titles(&zed.shelves[0].items, |a| &a.title), ["Tapes"]);
        assert!(store.local_artist_detail("r.none").is_none());
        let _ = std::fs::remove_dir_all(base);
    }

    fn sync_catalog_id(store: &LibraryStore, album_id: &str, catalog_id: &str) {
        let album = (album_id.to_owned(), String::new(), false, 0, String::new());
        let catalog_ids = HashMap::from([(album_id.to_owned(), catalog_id.to_owned())]);
        store.apply_daap_groups_metadata(&[album], &catalog_ids, &[]);
    }

    #[test]
    fn artists_link_to_apple_music_when_their_songs_agree() {
        let (store, base) = daap_library();
        let mut songs = store.songs_by_ids(&HashSet::from(["i.1".to_owned(), "i.2".to_owned()]));
        let mut air = |first: &str, second: &str| {
            songs[0].artist_catalog_id = first.into();
            songs[1].artist_catalog_id = second.into();
            store.put_songs(&songs);
            let edited = store.read_artists().unwrap();
            store.rebuild_daap_derived_collections();
            let artists = store.read_artists().unwrap();
            let ids = |artists: &[LockupItem]| -> HashMap<String, String> {
                let ids = artists.iter().map(|a| (a.id.clone(), a.catalog_id.clone()));
                ids.collect()
            };
            assert_eq!(ids(&edited), ids(&artists));
            let others = artists.iter().filter(|a| a.id != "r.air");
            assert!(others.map(|a| &a.catalog_id).all(String::is_empty));
            let air = artists.iter().find(|a| a.id == "r.air").unwrap();
            air.catalog_id.clone()
        };
        assert_eq!(air("55", "55"), "55");
        assert_eq!(air("", "55"), "55");
        assert_eq!(air("55", "66"), "");
        assert_eq!(air("", ""), "");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn songs_keep_library_and_catalog_ids_apart() {
        let (store, base) = daap_library();
        let mut songs = store.songs_by_ids(&HashSet::from(["i.1".to_owned()]));
        songs[0].album_catalog_id = "77".into();
        songs[0].artist_catalog_id = "55".into();
        store.put_songs(&songs);
        let ids = |id| {
            let song = store.song(id).unwrap();
            [
                song.album_id,
                song.album_catalog_id,
                song.artist_id,
                song.artist_catalog_id,
            ]
        };
        assert_eq!(ids("i.1"), ["l.moon", "77", "r.air", "55"]);
        assert_eq!(ids("i.2"), ["l.moon", "", "r.air", ""]);

        let row = TrackItem {
            id: "i.1".into(),
            ..Default::default()
        };
        let page = store.local_playlist_detail("p.1", vec![row]);
        assert_eq!(page.tracks[0].album_catalog_id, "77");
        assert_eq!(page.tracks[0].artist_catalog_id, "55");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn library_albums_keep_the_catalog_id_from_the_sync() {
        let (store, base) = daap_library();
        sync_catalog_id(&store, "l.moon", "77");
        store.rebuild_daap_derived_collections();

        assert_eq!(store.library_ids_of_album("77"), ["l.moon"]);
        assert!(store.library_ids_of_album("901").is_empty());
        assert!(store.library_ids_of_album("").is_empty());
        assert!(store.library_ids_of_album("0").is_empty());
        let hits = store
            .albums_page()
            .unwrap()
            .shelves
            .remove(0)
            .items
            .remove(0)
            .id;
        sync_catalog_id(&store, &hits, "77");
        assert_eq!(store.library_ids_of_album("77").len(), 2);
        let recent = store.recently_added_page().unwrap().shelves.remove(0).items;
        let moon = recent.iter().find(|a| a.id == "l.moon").unwrap();
        assert_eq!(moon.catalog_id, "77");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_catalog_album_is_in_the_library_when_all_its_songs_are() {
        let (store, base) = daap_library();
        sync_catalog_id(&store, "l.moon", "77");
        let in_library = |songs: [(u32, u32); 2], track_count: u32, disc_count: u32| {
            let tags = songs.map(|(disc, track)| {
                serde_json::json!({
                    "disc_number": disc, "track_number": track,
                    "track_count": track_count, "disc_count": disc_count,
                })
            });
            store.save_song_tags([(1, &tags[0]), (2, &tags[1])], &[], true);
            store.has_catalog_item(77)
        };
        assert!(in_library([(1, 1), (1, 2)], 2, 1));
        assert!(!in_library([(1, 1), (1, 2)], 3, 1));
        assert!(!in_library([(1, 1), (1, 1)], 2, 1));
        assert!(in_library([(1, 1), (2, 1)], 1, 2));
        assert!(!in_library([(1, 1), (1, 2)], 2, 2));
        assert!(!in_library([(1, 1), (1, 2)], 0, 0));
        assert!(!store.has_catalog_item(78));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn daap_ids_are_found_by_song_catalog_and_album() {
        let (store, base) = daap_library();
        let albums = store.albums_page().unwrap().shelves.remove(0).items;
        assert_eq!(store.find_daap_ids_for_ref("i.1"), [1]);
        assert_eq!(store.find_daap_ids_for_ref("901"), [2]);
        assert_eq!(store.find_daap_ids_for_ref("l.moon"), [1, 2]);
        assert_eq!(store.find_daap_ids_for_ref(&albums[3].id), [3, 4]);
        assert_eq!(store.find_daap_ids_for_ref("daap.3"), [3]);
        assert!(store.find_daap_ids_for_ref("missing").is_empty());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn playlist_tracks_are_filled_in_from_library_songs_and_videos() {
        let (store, base) = daap_library();
        store.save_music_videos(
            Vec::new(),
            vec![TrackItem {
                id: "i.video".into(),
                catalog_id: "777".into(),
                title: "Clip".into(),
                ..Default::default()
            }],
        );
        let entry = |id: &str, catalog_id: &str| TrackItem {
            id: id.into(),
            catalog_id: catalog_id.into(),
            ..Default::default()
        };
        let page = store.local_playlist_detail(
            "p.1",
            vec![
                entry("i.5", ""),
                entry("daap.1", ""),
                entry("", "901"),
                entry("", "777"),
                entry("i.gone", ""),
            ],
        );
        let shown: Vec<_> = page
            .tracks
            .iter()
            .map(|t| (t.id.as_str(), t.title.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("i.5", "Mixed"),
                ("i.1", "Second"),
                ("i.2", "First"),
                ("i.video", "Clip"),
                ("i.gone", ""),
            ]
        );
        assert_eq!(page.artwork_url, "moon.jpg");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_song_listed_twice_is_saved_once() {
        let base = std::env::temp_dir().join(format!("amuseic-dup-songs-{}", std::process::id()));
        let store = LibraryStore::new(Some(base.clone()));
        let tracks = [
            sample_track("i.1"),
            sample_track("i.2"),
            sample_track("i.1"),
        ];
        store.save_songs_shared(Arc::new(tracks.into_iter().collect()));
        assert_eq!(store.songs_all().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn daap_containers_filter_unnamed_nest_folders_and_preserve_delta_titles() {
        let store = LibraryStore::new(None);

        let mut folder = sample_lockup("daap.pl.10", "library-playlist-folders");
        folder.title = "Folodeler".into();
        folder.is_folder = false; // auto-promoted because child references parent_id 10

        let mut child = sample_lockup("p.child", "library-playlists");
        child.title = "Inside Folder".into();
        child.can_edit = true;

        let mut unnamed = sample_lockup("daap.pl.99", "library-playlists");
        unnamed.title = "   ".into();

        let mut fav = sample_lockup("p.fav", "library-playlists");
        fav.title = "Favourite Songs".into();
        fav.is_favorite_songs = true;

        let (merged, cmap) = store.apply_daap_containers_sync(
            vec![
                (10, 0, folder),
                (11, 10, child),
                (99, 0, unnamed),
                (12, 0, fav),
            ],
            &[],
            true,
        );
        store.record_daap_commit(1, None, Some(cmap), "id-ID", 1, true);

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].title, "Folodeler");
        assert!(merged[0].is_folder);
        assert_eq!(merged[0].children.len(), 1);
        assert_eq!(merged[0].children[0].title, "Inside Folder");
        assert_eq!(merged[1].title, "Favourite Songs");
        assert!(merged[1].is_favorite_songs);
        assert!(!store.playlists_need_heal());
        assert_eq!(store.find_daap_container_id("p.child"), Some(11));

        // Delta update with empty title preserves existing title and stays nested.
        let mut delta_child = sample_lockup("p.child", "library-playlists");
        delta_child.title.clear();
        let (after_delta, _) =
            store.apply_daap_containers_sync(vec![(11, 10, delta_child)], &[], false);
        assert_eq!(after_delta.len(), 2);
        assert_eq!(after_delta[0].children[0].title, "Inside Folder");

        // Cached playlists with unnamed entries or missing is_folder trigger heal.
        let mut broken = sample_lockup("daap.pl.77", "library-playlists");
        broken.title.clear();
        store.save_playlists(vec![broken]);
        assert!(store.playlists_need_heal());
        assert!(store.playlists_items().unwrap().is_empty());
    }

    #[test]
    fn a_delta_sync_moves_a_playlist_whose_folder_changed() {
        let store = LibraryStore::new(None);
        let playlist = || sample_lockup("p.1", "library-playlists");
        let folder = |id: &str| LockupItem {
            is_folder: true,
            ..sample_lockup(id, "library-playlist-folders")
        };
        let (_, cmap) = store.apply_daap_containers_sync(
            vec![(10, 0, folder("p.a")), (11, 0, playlist())],
            &[],
            true,
        );
        store.record_daap_commit(1, None, Some(cmap), "en-GB", 1, true);

        let (moved, _) = store.apply_daap_containers_sync(
            vec![(11, 12, playlist()), (12, 0, folder("p.b"))],
            &[],
            false,
        );
        assert_eq!(moved.len(), 2);
        assert_eq!(moved[1].id, "p.b");
        assert_eq!(moved[1].children[0].id, "p.1");

        let (back, _) = store.apply_daap_containers_sync(vec![(11, 0, playlist())], &[], false);
        assert_eq!(back.len(), 3);
        assert!(back.iter().all(|item| item.children.is_empty()));
    }

    #[test]
    fn a_delta_sync_moves_a_folder_into_a_new_folder_listed_after_it() {
        let store = LibraryStore::new(None);
        let folder = |id: &str| LockupItem {
            is_folder: true,
            ..sample_lockup(id, "library-playlist-folders")
        };
        let child = sample_lockup("p.1", "library-playlists");
        let (_, cmap) = store.apply_daap_containers_sync(
            vec![(10, 0, folder("p.a")), (11, 10, child)],
            &[],
            true,
        );
        store.record_daap_commit(1, None, Some(cmap), "en-GB", 1, true);

        let (moved, _) = store.apply_daap_containers_sync(
            vec![(10, 12, folder("p.a")), (12, 0, folder("p.b"))],
            &[],
            false,
        );
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].id, "p.b");
        assert_eq!(moved[0].children[0].id, "p.a");
        assert_eq!(moved[0].children[0].children[0].id, "p.1");
    }

    #[test]
    fn a_delta_sync_can_swap_a_folder_with_the_one_inside_it() {
        let store = LibraryStore::new(None);
        let folder = |id: &str| LockupItem {
            is_folder: true,
            ..sample_lockup(id, "library-playlist-folders")
        };
        let (_, cmap) = store.apply_daap_containers_sync(
            vec![(10, 0, folder("p.a")), (12, 10, folder("p.b"))],
            &[],
            true,
        );
        store.record_daap_commit(1, None, Some(cmap), "en-GB", 1, true);

        let (swapped, _) = store.apply_daap_containers_sync(
            vec![(10, 12, folder("p.a")), (12, 0, folder("p.b"))],
            &[],
            false,
        );
        assert_eq!(swapped.len(), 1);
        assert_eq!(swapped[0].id, "p.b");
        assert_eq!(swapped[0].children[0].id, "p.a");
        assert!(swapped[0].children[0].children.is_empty());
    }

    #[test]
    fn moving_a_playlist_locally_can_be_undone() {
        let base = temp_base("move-playlist");
        let store = LibraryStore::new(Some(base.clone()));
        store.save_playlists(vec![
            LockupItem {
                is_folder: true,
                ..sample_lockup("p.a", "library-playlist-folders")
            },
            sample_lockup("p.1", "library-playlists"),
        ]);

        assert_eq!(store.move_playlist_locally("p.1", "p.missing"), None);
        let old_folder = store.move_playlist_locally("p.1", "p.a").unwrap();
        let items = store.playlists_items().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].children[0].id, "p.1");

        store.undo_playlist_move("p.1", "p.other", &old_folder);
        assert_eq!(store.playlists_items().unwrap().len(), 1);
        store.undo_playlist_move("p.1", "p.a", &old_folder);
        let items = store.playlists_items().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items[0].children.is_empty());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn search_matches_every_field_and_hidden_songs_do_not_use_up_the_limit() {
        let base = temp_base("songs-containing");
        let store = LibraryStore::new(Some(base.clone()));
        let song = |id: &str| TrackItem {
            in_library: true,
            artist_name: "Some Artist".into(),
            album_name: "An Album".into(),
            genre_names: vec!["Jazz".into()],
            ..daap_track(id, "Tune")
        };
        let (_, id_map) =
            store.apply_daap_songs_sync(vec![(1, song("i.1")), (2, song("i.2"))], &[], true);
        store.record_daap_commit(1, Some(id_map), None, "en-GB", 1, true);

        for text in ["tune", "some art", "an alb", "jazz", "jazz tune", "artsit"] {
            assert_eq!(store.songs_containing(text, 9).unwrap().len(), 2, "{text}");
        }
        assert!(
            store
                .songs_containing("tune missing", 9)
                .unwrap()
                .is_empty()
        );
        let first = store.songs_containing("tune", 1).unwrap();
        assert_eq!(first.len(), 1);
        store.hide_item(&first[0].id);
        let next = store.songs_containing("tune", 1).unwrap();
        assert_eq!(next.len(), 1);
        assert_ne!(next[0].id, first[0].id);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn album_artists_name_the_artists_and_find_songs() {
        let base = temp_base("album-artist-name");
        let store = LibraryStore::new(Some(base.clone()));
        let song = |id: &str, artist: &str| TrackItem {
            in_library: true,
            artist_id: "r.bbc".into(),
            artist_name: artist.into(),
            ..daap_track(id, "Tune")
        };
        let tag = |name: &str| serde_json::json!({ "album_artist": name });
        let (bbc, other) = (tag("The BBC Radiophonic Workshop"), tag("Electrophon"));
        store.save_song_tags([(1, &other), (2, &bbc), (3, &bbc)], &[], true);
        let songs = vec![
            (1, song("i.1", "Brian Hodgson")),
            (2, song("i.2", "Delia Derbyshire")),
            (3, song("i.3", "John Baker")),
        ];
        let (_, id_map) = store.apply_daap_songs_sync(songs, &[], true);
        store.record_daap_commit(1, Some(id_map), None, "en-GB", 1, true);
        store.rebuild_daap_derived_collections();

        let artists = store.read_artists().unwrap();
        assert_eq!(
            titles(&artists, |a| &a.title),
            ["The BBC Radiophonic Workshop"]
        );
        for (term, count) in [("bbc workshop", 2), ("electrophon", 1)] {
            assert_eq!(store.songs_containing(term, 9).unwrap().len(), count);
            let shelves = store.search_local(term).unwrap().shelves;
            let songs = shelves.iter().find(|s| s.id == "library-search-songs");
            assert_eq!(songs.unwrap().tracks.len(), count);
        }
        for name in ["bbc worksop", "delia", "john baker"] {
            assert_eq!(store.artists_matching(name).unwrap(), ["r.bbc"], "{name}");
            let shelves = store.search_local(name).unwrap().shelves;
            assert!(
                shelves
                    .iter()
                    .any(|s| s.id == "library-search-library-artists")
            );
        }
        assert!(store.artists_matching("tune").unwrap().is_empty());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn genre_opens_the_library_songs_counted_under_it() {
        let base = temp_base("genre-songs");
        let store = LibraryStore::new(Some(base.clone()));
        let song = |id: &str, genres: &[&str]| TrackItem {
            in_library: true,
            genre_names: genres.iter().map(|&g| g.into()).collect(),
            ..daap_track(id, "Tune")
        };
        let songs = vec![
            (1, song("i.1", &["Hip-Hop/Rap", "Music"])),
            (2, song("i.2", &["Jazz", "Hip-Hop/Rap"])),
            (3, song("i.3", &["Hip-Hop/Rap"])),
        ];
        let (_, id_map) = store.apply_daap_songs_sync(songs, &[], true);
        store.record_daap_commit(1, Some(id_map), None, "en-GB", 1, true);

        let genres = store.genres_page().unwrap();
        let tile = &genres.shelves[0].items[0];
        assert_eq!(tile.subtitle, "2 songs");
        assert_eq!(tile.route_path, "/library/genres?name=Hip-Hop%2FRap");

        let page = store.genre_page("Hip-Hop/Rap");
        assert_eq!(page.title, "Hip-Hop/Rap");
        let mut ids: Vec<&str> = page.tracks.iter().map(|t| t.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["i.1", "i.3"]);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn composer_opens_the_library_songs_counted_under_them() {
        let base = temp_base("composer-songs");
        let store = LibraryStore::new(Some(base.clone()));
        let song = |id: &str, composer: &str| TrackItem {
            in_library: true,
            composer_name: composer.into(),
            ..daap_track(id, "Tune")
        };
        let songs = vec![
            (1, song("i.1", "Lennon/McCartney")),
            (2, song("i.2", "")),
            (3, song("i.3", "Satie")),
        ];
        let (_, id_map) = store.apply_daap_songs_sync(songs, &[], true);
        store.record_daap_commit(1, Some(id_map), None, "en-GB", 1, true);

        let composers = store.composers_page().unwrap();
        let tile = &composers.shelves[0].items[0];
        assert_eq!(
            tile.route_path,
            "/library/composers?name=Lennon%2FMcCartney"
        );

        let page = store.composer_page("Lennon/McCartney");
        assert_eq!(page.title, "Lennon/McCartney");
        let ids: Vec<&str> = page.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["i.1"]);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn finds_library_songs_by_catalog_id() {
        let base = temp_base("catalog-song");
        let store = LibraryStore::new(Some(base.clone()));
        let song = |id: &str, catalog_id: &str, in_library: bool| TrackItem {
            catalog_id: catalog_id.into(),
            in_library,
            ..daap_track(id, "Song")
        };
        store.apply_daap_songs_sync(vec![(1, song("i.1", "11", true))], &[], true);
        let playlist_only = HashMap::from([(2, song("i.2", "22", false))]);
        store.apply_daap_playlist_only_sync(playlist_only, [], true);

        assert!(store.has_catalog_item(11));
        assert!(!store.has_catalog_item(22));
        assert!(!store.has_catalog_item(0));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn playlist_only_songs_show_in_their_playlist_as_not_in_the_library() {
        let base = temp_base("playlist-only");
        let store = LibraryStore::new(Some(base.clone()));
        let owned = TrackItem {
            in_library: true,
            ..daap_track("i.1", "Owned")
        };
        let (_, id_map) = store.apply_daap_songs_sync(vec![(1, owned)], &[], true);
        store.record_daap_commit(1, Some(id_map), None, "en-GB", 1, true);
        let extra = TrackItem {
            in_library: false,
            ..daap_track("i.2", "Playlist only")
        };
        let bare = |id: &str| TrackItem {
            id: id.into(),
            in_library: true,
            ..Default::default()
        };

        store.apply_daap_playlist_only_sync(HashMap::from([(2, extra)]), [], true);

        let reopened = LibraryStore::new(Some(base.clone()));
        let rows = |store: &LibraryStore| -> Vec<(String, bool)> {
            store
                .local_playlist_detail("p.1", vec![bare("daap.1"), bare("daap.2")])
                .tracks
                .into_iter()
                .map(|t| (t.title, t.in_library))
                .collect()
        };
        assert_eq!(
            rows(&reopened),
            [("Owned".into(), true), ("Playlist only".into(), false)]
        );
        assert_eq!(reopened.find_daap_ids_for_ref("i.2"), [2]);
        let playlist_only = reopened.playlist_only_songs();
        assert!(!playlist_only.contains_key("i.1"));
        assert_eq!(playlist_only["i.2"].title, "Playlist only");
        assert_eq!(
            reopened.songs_window(0, 9, SongSort::default()).unwrap().1,
            1
        );
        assert_eq!(reopened.songs_containing("owne", 9).unwrap().len(), 1);
        assert!(reopened.songs_containing("playlist", 9).unwrap().is_empty());

        reopened.apply_daap_playlist_only_sync(HashMap::new(), [2], false);
        assert_eq!(rows(&reopened)[1], (String::new(), true));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn daap_containers_propagate_collaborative_host_to_detail() {
        let store = LibraryStore::new(None);
        let mut collab = sample_lockup("p.aduh", "library-playlists");
        collab.title = "aduh".into();
        collab.catalog_id = "pl.u-ADUH123".into();
        collab.has_collaboration = true;
        collab.is_collaborative_host = true;
        collab.can_edit = true;

        let (merged, cmap) = store.apply_daap_containers_sync(vec![(55, 0, collab)], &[], true);
        store.record_daap_commit(1, None, Some(cmap), "id-ID", 1, true);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].has_collaboration);
        assert!(merged[0].is_collaborative_host);

        let detail = store.local_playlist_detail("p.aduh", Vec::new());
        assert!(detail.has_collaboration);
        assert!(detail.is_collaborative_host);
        assert_eq!(detail.catalog_id, "pl.u-ADUH123");
    }

    #[test]
    fn update_playlist_collaboration_meta_updates_nested_folder_playlist() {
        let store = LibraryStore::new(None);
        let mut folder = sample_lockup("daap.pl.10", "library-playlist-folders");
        folder.title = "Folodeler".into();
        folder.is_folder = true;

        let mut child = sample_lockup("p.aduh", "library-playlists");
        child.title = "aduh".into();
        child.has_collaboration = true;
        child.is_collaborative_host = false;
        child.can_edit = true;

        let (_, cmap) =
            store.apply_daap_containers_sync(vec![(10, 0, folder), (11, 10, child)], &[], true);
        store.record_daap_commit(1, None, Some(cmap), "id-ID", 1, true);

        store.update_playlist_collaboration_meta("p.aduh", true, true, "pl.u-ADUH999");

        let detail = store.local_playlist_detail("p.aduh", Vec::new());
        assert!(detail.has_collaboration);
        assert!(detail.is_collaborative_host);
        assert_eq!(detail.catalog_id, "pl.u-ADUH999");
    }

    #[test]
    fn custom_playlist_artwork_does_not_fallback_to_first_track_bg_color() {
        let store = LibraryStore::new(None);
        let mut pl = sample_lockup("p.custom1", "library-playlists");
        pl.title = "Kesurupan".into();
        pl.artwork_url = "/custom/cover-1.jpg".into();
        pl.bg_color.clear();
        store.save_playlists(vec![pl]);

        let track = TrackItem {
            id: "i.t1".into(),
            title: "Rock N Roll".into(),
            artwork_url: "/track/cover.jpg".into(),
            artwork_colors: vec!["#090909".into()],
            ..Default::default()
        };

        let detail = store.local_playlist_detail("p.custom1", vec![track.clone()]);
        assert_eq!(detail.artwork_url, "/custom/cover-1.jpg");
        assert!(detail.bg_color.is_empty());

        let mut pl_no_art = sample_lockup("p.noart", "library-playlists");
        pl_no_art.title = "No Art".into();
        pl_no_art.artwork_url.clear();
        pl_no_art.bg_color.clear();
        store.save_playlists(vec![pl_no_art]);

        let detail_no_art = store.local_playlist_detail("p.noart", vec![track]);
        assert_eq!(detail_no_art.bg_color, "#090909");
    }

    #[test]
    fn update_and_clear_playlist_bg_color_updates_nested_and_detail() {
        let store = LibraryStore::new(None);
        let mut folder = sample_lockup("daap.pl.10", "library-playlist-folders");
        folder.is_folder = true;
        let mut child = sample_lockup("p.nested1", "library-playlists");
        child.artwork_url = "/custom/art1.jpg".into();
        folder.children = vec![child];
        store.save_playlists(vec![folder]);

        let detail = store.local_playlist_detail("p.nested1", Vec::new());
        store.save_detail(LibraryDetailKind::Playlist, "p.nested1", "en-US", detail);

        store.update_playlist_bg_color("p.nested1", "#4884e0");
        let updated = store
            .get_detail(LibraryDetailKind::Playlist, "p.nested1", "en-US")
            .expect("detail");
        assert_eq!(updated.bg_color, "#4884e0");
        assert!(updated.is_dark_ambient);

        let items = store.playlists_items().expect("playlists");
        assert_eq!(items[0].children[0].bg_color, "#4884e0");

        store.clear_playlist_bg_color("p.nested1");
        assert!(
            store
                .get_detail(LibraryDetailKind::Playlist, "p.nested1", "en-US")
                .is_none()
        );
        let items_after = store.playlists_items().expect("playlists");
        assert!(items_after[0].children[0].bg_color.is_empty());
    }

    #[test]
    fn daap_containers_sync_drops_stale_bg_color_when_artwork_url_changes() {
        let store = LibraryStore::new(None);
        let mut initial = sample_lockup("p.artchange", "library-playlists");
        initial.artwork_url = "/custom/v1.jpg".into();
        initial.bg_color = "#4884e0".into();
        store.apply_daap_containers_sync(vec![(42, 0, initial)], &[], true);

        let mut same_art = sample_lockup("p.artchange", "library-playlists");
        same_art.artwork_url = "/custom/v1.jpg".into();
        same_art.bg_color.clear();
        let (merged_same, _) =
            store.apply_daap_containers_sync(vec![(42, 0, same_art)], &[], false);
        assert_eq!(merged_same[0].bg_color, "#4884e0");

        let mut new_art = sample_lockup("p.artchange", "library-playlists");
        new_art.artwork_url = "/custom/v2.jpg".into();
        new_art.bg_color.clear();
        let (merged_new, _) = store.apply_daap_containers_sync(vec![(42, 0, new_art)], &[], false);
        assert!(merged_new[0].bg_color.is_empty());
    }

    #[test]
    fn sqlite_db_is_created_without_legacy_json_files_and_persists_pins() {
        let base = temp_base("sqlite-ml3");
        let now = 1_750_000_000;
        let (store, _probe) = seed_complete_store(&base, now);

        let db_path = store.db_path().expect("db path");
        assert!(db_path.exists(), "library.db should exist");
        let cache_dir = store.cache_dir().expect("cache dir");
        assert!(!cache_dir.join("songs.json").exists());
        assert!(!cache_dir.join("sync_meta.json").exists());

        store.save_daap_pins(&[StoredPin {
            item_pid: 4242,
            entity_type: 2,
            position: 0,
            position_uuid: "pin-uuid-1".into(),
            action: 1,
            timestamp: now as i64,
            cloud_id: "pl.u-PIN1".into(),
        }]);

        let reloaded = LibraryStore::new(Some(base.clone()));
        assert!(reloaded.load_from_disk_if_needed());
        let pins = reloaded.daap_pins();
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].item_pid, 4242);
        assert_eq!(pins[0].cloud_id, "pl.u-PIN1");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn daap_artwork_hydration_covers_uploaded_tracks_and_persists_to_sqlite() {
        let base = temp_base("daap-artwork");
        let store = LibraryStore::new(Some(base.clone()));

        let mut track1 = TrackItem {
            id: "i.dlvq9oJFzrRVeZ8".into(),
            title: "Manshola".into(),
            artist_name: "Nasyid Gontor".into(),
            album_name: "The Best Of Nasyid Gontor".into(),
            album_id: "l.GONTOR1".into(),
            artist_id: "r.GONTOR1".into(),
            date_added_unix: 100,
            ..Default::default()
        };
        let track2 = TrackItem {
            id: "i.dlvq9oJFzrRVeZ9".into(),
            title: "Belajar Bahasa".into(),
            artist_name: "Nasyid Gontor".into(),
            album_name: "The Best Of Nasyid Gontor".into(),
            album_id: "l.GONTOR1".into(),
            artist_id: "r.GONTOR1".into(),
            date_added_unix: 100,
            ..Default::default()
        };
        track1.catalog_id.clear();

        let (_, id_map) =
            store.apply_daap_songs_sync(vec![(501, track1), (502, track2)], &[], true);
        store.record_daap_commit(10, Some(id_map), None, "id-ID", 1_750_000_000, true);
        store.rebuild_daap_derived_collections();

        assert!(store.albums_missing_artwork_or_bg().is_empty());
        let missing = store.albums_missing_daap_artwork();
        assert_eq!(
            missing,
            vec![("l.GONTOR1".to_owned(), 501, "l.GONTOR1".to_owned())]
        );

        let updates = HashMap::from([(
            "501".to_owned(),
            (
                "https://example.test/daap/nasyid.jpg".to_owned(),
                "#112233".to_owned(),
            ),
        )]);
        assert!(store.apply_daap_hydrated_artworks(&updates));
        assert!(store.albums_missing_daap_artwork().is_empty());

        let reloaded = LibraryStore::new(Some(base.clone()));
        assert!(reloaded.load_from_disk_if_needed());
        let songs = reloaded.songs_all().expect("songs");
        assert_eq!(songs.len(), 2);
        for song in songs.iter() {
            assert_eq!(song.artwork_url(), "https://example.test/daap/nasyid.jpg");
        }
        let albums = reloaded.albums_page().unwrap().shelves.remove(0).items;
        assert_eq!(
            albums[0].artwork_url,
            "https://example.test/daap/nasyid.jpg"
        );
        assert_eq!(albums[0].bg_color, "#112233");
        let artists = reloaded.artists_page().unwrap().shelves.remove(0).items;
        assert_eq!(
            artists[0].artwork_url,
            "https://example.test/daap/nasyid.jpg"
        );
        let detail = reloaded.local_album_detail("l.GONTOR1").unwrap();
        assert_eq!(detail.artwork_url, "https://example.test/daap/nasyid.jpg");
        assert_eq!(detail.bg_color, "#112233");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fresh_daap_sync_resolves_playlist_tracks_before_record_daap_commit() {
        let base = temp_base("daap-fresh-playlist-resolve");
        let store = LibraryStore::new(Some(base.clone()));

        let song = TrackItem {
            id: "i.ROMANTIS1".into(),
            title: "Lagu Romantis".into(),
            artist_name: "Penyanyi".into(),
            album_name: "Album Romantis".into(),
            duration_ms: 210_000,
            artwork_url: "https://example.test/romantis.jpg".into(),
            kind: "library-songs".into(),
            in_library: true,
            ..Default::default()
        };
        store.apply_daap_songs_sync(vec![(4201, song)], &[], true);
        store.apply_daap_containers_sync(
            vec![(
                9001,
                0,
                LockupItem {
                    id: "p.ROMANTIS".into(),
                    kind: "library-playlists".into(),
                    title: "romantis".into(),
                    in_library: true,
                    ..Default::default()
                },
            )],
            &[],
            true,
        );

        let raw_track = TrackItem {
            id: "daap.4201".into(),
            ..Default::default()
        };
        let detail =
            store.local_playlist_detail_with_extra("p.ROMANTIS", vec![raw_track], &HashMap::new());
        assert_eq!(detail.tracks.len(), 1);
        assert_eq!(detail.tracks[0].id, "i.ROMANTIS1");
        assert_eq!(detail.tracks[0].title, "Lagu Romantis");
        assert_eq!(detail.tracks[0].artist_name, "Penyanyi");
        assert_eq!(detail.tracks[0].album_name, "Album Romantis");
        assert_eq!(detail.tracks[0].duration_ms, 210_000);
        assert_eq!(store.find_daap_container_id("p.ROMANTIS"), Some(9001));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn edited_songs_regroup_and_show_in_cached_playlists() {
        let base = temp_base("edited-songs");
        let store = LibraryStore::new(Some(base.clone()));
        let song = |id: &str, album: &str, artist: &str| TrackItem {
            id: format!("i.{id}"),
            title: id.into(),
            album_id: format!("l.{album}"),
            album_name: album.into(),
            album_catalog_id: "1".into(),
            artist_catalog_id: "10".into(),
            artist_id: format!("r.{artist}"),
            artist_name: artist.into(),
            kind: "library-songs".into(),
            in_library: true,
            ..Default::default()
        };
        let songs = [
            song("a1", "A", "X"),
            song("a2", "A", "X"),
            song("b1", "B", "X"),
            song("c1", "C", "Y"),
        ];
        let incoming = (1..).zip(songs.clone()).collect();
        store.apply_daap_songs_sync(incoming, &[], true);
        store.rebuild_daap_derived_collections();
        let page = PageData {
            tracks: vec![TrackItem {
                album_catalog_id: String::new(),
                artist_catalog_id: String::new(),
                ..songs[0].clone()
            }],
            ..Default::default()
        };
        store.save_detail(LibraryDetailKind::Playlist, "p.1", "en", page);

        let edit = |ids: &[&str], change: &dyn Fn(&mut TrackItem)| {
            let ids = ids.iter().map(|id| format!("i.{id}")).collect();
            let mut tracks = store.songs_by_ids(&ids);
            tracks.iter_mut().for_each(change);
            store.regroup_edited_songs(&mut tracks, &HashMap::new());
            tracks
        };
        let to_album =
            |name: &'static str| move |track: &mut TrackItem| track.album_name = name.into();
        let moved = edit(&["a1"], &to_album("B"));
        assert_eq!(moved[0].album_id, "l.B");
        assert_eq!(moved[0].album_catalog_id, "");
        assert_eq!(moved[0].artist_catalog_id, "10");
        assert_eq!(edit(&["a1"], &to_album("New"))[0].album_id, "");
        let whole = edit(&["a1", "a2"], &to_album("New"));
        assert!(whole.iter().all(|track| track.album_id == "l.A"));
        assert!(whole.iter().all(|track| track.album_catalog_id == "1"));
        let joined = edit(&["a1", "a2"], &to_album("B"));
        assert!(joined.iter().all(|track| track.album_id == "l.B"));
        assert!(joined.iter().all(|t| t.album_catalog_id.is_empty()));
        let same_name = edit(&["c1"], &to_album("B"));
        assert_eq!(same_name[0].album_id, "l.C");
        let joined = edit(&["c1"], &|track| {
            track.album_name = "B".into();
            track.artist_name = "X".into();
        });
        assert_eq!(joined[0].album_id, "l.B");
        assert_eq!(joined[0].artist_id, "r.X");
        store.put_songs(&joined);
        let found = store.search_local("B").unwrap();
        let albums = found.shelves.iter().find(|s| s.title == "Albums").unwrap();
        let ids: Vec<_> = albums.items.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["l.B"]);
        assert_eq!(store.local_album_detail("l.C").unwrap().resource_id, "l.B");
        store.put_songs(&songs[3..]);
        let artist = edit(&["a1"], &|track| track.artist_name = "Y".into());
        assert_eq!(artist[0].artist_id, "r.Y");
        assert_eq!(artist[0].artist_catalog_id, "");
        assert_eq!(artist[0].album_id, "l.A");
        assert_eq!(artist[0].album_catalog_id, "1");

        store.put_songs(&whole);
        assert_eq!(store.local_album_detail("l.A").unwrap().title, "New");
        let playlist = store
            .get_detail(LibraryDetailKind::Playlist, "p.1", "en")
            .unwrap();
        assert_eq!(playlist.tracks[0].album_name, "New");
        assert_eq!(playlist.tracks[0].album_catalog_id, "1");
        assert_eq!(playlist.tracks[0].artist_catalog_id, "10");

        let resynced = whole.iter().cloned().map(|track| TrackItem {
            album_id: "l.New".into(),
            artist_id: "r.New".into(),
            ..track
        });
        store.apply_daap_songs_sync((1..).zip(resynced).collect(), &[], false);
        let album = store.local_album_detail("l.A").unwrap();
        assert_eq!((&*album.resource_id, album.tracks.len()), ("l.New", 2));
        assert_eq!(store.local_artist_detail("r.X").unwrap().tracks.len(), 1);
        store.put_songs(&whole);

        store.put_songs(&songs[..2]);
        assert_eq!(store.local_album_detail("l.A").unwrap().title, "A");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn songs_are_read_again_only_after_a_write() {
        let base = temp_base("song-list-cache");
        let store = LibraryStore::new(Some(base.clone()));
        let track = TrackItem {
            id: "i.1".into(),
            title: "Old".into(),
            kind: "library-songs".into(),
            in_library: true,
            ..Default::default()
        };
        store.apply_daap_songs_sync([(1, track.clone())].into(), &[], true);
        let first = store.songs_all().unwrap();
        assert!(Arc::ptr_eq(&first, &store.songs_all().unwrap()));

        let title = || {
            store
                .songs_all()
                .unwrap()
                .iter()
                .next()
                .unwrap()
                .title()
                .to_owned()
        };
        for (writer, name) in [
            (&store, "New"),
            (&LibraryStore::new(Some(base.clone())), "Newer"),
        ] {
            writer.put_songs(&[TrackItem {
                title: name.into(),
                ..track.clone()
            }]);
            assert_eq!(title(), name);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn edited_songs_join_the_album_with_the_same_album_artist() {
        let base = temp_base("edited-album-artist");
        let store = LibraryStore::new(Some(base.clone()));
        let song = |id: &str, album: &str, artist: &str| TrackItem {
            id: format!("i.{id}"),
            title: id.into(),
            album_id: format!("l.{id}"),
            album_name: album.into(),
            artist_name: artist.into(),
            kind: "library-songs".into(),
            in_library: true,
            ..Default::default()
        };
        let songs = [
            song("divide", "Divide", "Ed"),
            song("other", "Divide", "Ed & Khalid"),
            song("upload", "Upload", "Ed & Khalid"),
            song("untagged", "Divide", "Edd"),
        ];
        store.apply_daap_songs_sync((1..).zip(songs).collect(), &[], true);
        store.rebuild_daap_derived_collections();
        let tags = ["Ed", "Someone", "Khalid"].map(|name| HashMap::from([("album_artist", name)]));
        store.save_song_tags((1..).zip(&tags), &[], true);

        let album_ids = |edits: &[(&str, &str, &str, &str)]| {
            let edits: HashMap<_, _> = edits.iter().map(|edit| (edit.0.to_owned(), edit)).collect();
            let mut tracks = store.songs_by_ids(&edits.keys().cloned().collect());
            let mut album_artists = HashMap::new();
            for track in &mut tracks {
                let (_, album, artist, album_artist) = edits[&track.id];
                track.album_name = (*album).into();
                track.artist_name = (*artist).into();
                album_artists.insert(track.id.clone(), (*album_artist).to_owned());
            }
            store.regroup_edited_songs(&mut tracks, &album_artists);
            let ids: HashSet<_> = tracks.into_iter().map(|track| track.album_id).collect();
            let mut ids: Vec<_> = ids.into_iter().collect();
            ids.sort();
            ids.join(" ")
        };
        let guest = "Ed & Khalid";
        let divide = ("i.divide", "Divide", "Ed", "Ed");
        assert_eq!(
            album_ids(&[("i.upload", "Divide", guest, "Ed")]),
            "l.divide"
        );
        assert_eq!(
            album_ids(&[("i.upload", "Divide", guest, "Khalid")]),
            "l.upload"
        );
        assert_eq!(album_ids(&[("i.other", "Divide", guest, "Ed")]), "l.divide");
        assert_eq!(
            album_ids(&[("i.other", "Divide", guest, "Nobody")]),
            "l.other"
        );
        assert_eq!(
            album_ids(&[divide, ("i.upload", "Divide", guest, "Ed")]),
            "l.divide"
        );
        assert_eq!(
            album_ids(&[divide, ("i.other", "Divide", guest, "Ed")]),
            "l.divide"
        );
        let both_new = [
            ("i.divide", "Divide", "Ed", "Both"),
            ("i.other", "Divide", guest, "Both"),
        ];
        assert_eq!(album_ids(&both_new).split(' ').count(), 1);
        let new_name = both_new.map(|(id, _, artist, name)| (id, "New", artist, name));
        assert_eq!(album_ids(&new_name).split(' ').count(), 1);
        assert_eq!(album_ids(&[("i.untagged", "Divide", "Ed", "")]), "l.divide");
        assert_eq!(
            album_ids(&[("i.untagged", "Divide", guest, "Ed")]),
            "l.divide"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn compilations_show_the_artist_their_songs_share() {
        let base = temp_base("compilation-artist");
        let store = LibraryStore::new(Some(base.clone()));
        let song = |id: &str, artist: &str| TrackItem {
            id: format!("i.{id}"),
            title: id.into(),
            album_id: "l.plaid".into(),
            album_name: "Plaid".into(),
            artist_name: artist.into(),
            is_compilation: true,
            kind: "library-songs".into(),
            in_library: true,
            ..Default::default()
        };
        let sync = |artists: [&str; 2]| {
            let songs = [song("1", artists[0]), song("2", artists[1])];
            store.apply_daap_songs_sync((1..).zip(songs).collect(), &[], true);
            store.rebuild_daap_derived_collections();
        };
        let tag = |names: [&str; 2]| {
            let tags = names.map(|name| HashMap::from([("album_artist", name)]));
            store.save_song_tags((1..).zip(&tags), &[], true);
        };
        let shown = || {
            let recent = store.read_recently_added().unwrap().remove(0).subtitle;
            assert_eq!(store.read_albums().unwrap()[0].subtitle, recent);
            assert_eq!(
                store.local_album_detail("l.plaid").unwrap().subtitle,
                recent
            );
            recent
        };

        sync(["Ann", "Bob"]);
        assert_eq!(shown(), "Various Artists");
        sync(["Ann", "Ann"]);
        assert_eq!(shown(), "Ann");

        tag(["Band", "Band"]);
        sync(["Ann", "Bob"]);
        assert_eq!(shown(), "Band");
        tag(["Band", "Other"]);
        sync(["Ann", "Ann"]);
        assert_eq!(shown(), "Various Artists");

        tag(["Edited", "Edited"]);
        store.put_songs(&store.songs_by_ids(&["i.1".to_owned()].into()));
        assert_eq!(shown(), "Edited");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn albums_show_their_album_artist() {
        let base = temp_base("album-artist");
        let store = LibraryStore::new(Some(base.clone()));
        let credit = |name: &str| amuseic_core::models::ArtistCredit {
            id: format!("id-{name}"),
            name: name.into(),
        };
        let song = |id: &str| TrackItem {
            id: format!("i.{id}"),
            title: id.into(),
            album_id: "l.dozen".into(),
            album_name: "Dozen".into(),
            artist_name: "Ann & Bob".into(),
            artist_id: "r.both".into(),
            artists: vec![credit("Ann"), credit("Bob")],
            kind: "library-songs".into(),
            in_library: true,
            ..Default::default()
        };
        store.apply_daap_songs_sync((1..).zip([song("1"), song("2")]).collect(), &[], true);
        store.rebuild_daap_derived_collections();
        let shown_with = |names: [&str; 2]| {
            let tags = names.map(|name| HashMap::from([("album_artist", name)]));
            store.save_song_tags((1..).zip(&tags), &[], true);
            store.put_songs(&store.songs_by_ids(&["i.1".to_owned()].into()));
            let page = store.local_album_detail("l.dozen").unwrap();
            assert_eq!(store.read_albums().unwrap()[0].subtitle, page.subtitle);
            let links: Vec<_> = page.artists.into_iter().map(|credit| credit.name).collect();
            (page.subtitle, links.join(","), page.artist_id)
        };
        let shown = |[name, links, id]: [&str; 3]| (name.into(), links.into(), id.into());

        let both = || shown(["Ann & Bob", "Ann,Bob", "r.both"]);
        assert_eq!(shown_with(["", ""]), both());
        assert_eq!(shown_with(["Bob", "Bob"]), shown(["Bob", "Bob", "id-Bob"]));
        assert_eq!(shown_with(["Bob", "Ann"]), both());
        assert_eq!(shown_with(["Bob", ""]), shown(["Bob", "Bob", "id-Bob"]));
        assert_eq!(shown_with(["Joanne", "Joanne"]), shown(["Joanne", "", ""]));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cached_playlist_detail_picks_up_hydrated_song_artwork() {
        let base = temp_base("playlist-hydrated-art");
        let store = LibraryStore::new(Some(base.clone()));

        let song = TrackItem {
            id: "i.NAHJONG1".into(),
            catalog_id: "123456".into(),
            album_id: "l.ALB1".into(),
            title: "Sayang".into(),
            artist_name: "Via Vallen".into(),
            album_name: "Sayang - Single".into(),
            duration_ms: 306_000,
            kind: "library-songs".into(),
            in_library: true,
            ..Default::default()
        };
        store.apply_daap_songs_sync(vec![(7001, song)], &[], true);
        store.rebuild_daap_derived_collections();
        store.apply_daap_containers_sync(
            vec![(
                8001,
                0,
                LockupItem {
                    id: "p.NAHJONG".into(),
                    kind: "library-playlists".into(),
                    title: "Nahjong".into(),
                    in_library: true,
                    ..Default::default()
                },
            )],
            &[],
            true,
        );

        let prebuilt = store.local_playlist_detail(
            "p.NAHJONG",
            vec![TrackItem {
                id: "daap.7001".into(),
                ..Default::default()
            }],
        );
        assert!(prebuilt.tracks[0].artwork_url.is_empty());
        store.save_detail(LibraryDetailKind::Playlist, "p.NAHJONG", "id", prebuilt);

        let updates = HashMap::from([(
            "7001".to_owned(),
            (
                "https://example.test/sayang.jpg".to_owned(),
                "#aa1122".to_owned(),
            ),
        )]);
        assert!(store.apply_daap_hydrated_artworks(&updates));

        let detail = store
            .get_detail(LibraryDetailKind::Playlist, "p.NAHJONG", "id")
            .expect("cached playlist");
        assert_eq!(
            detail.tracks[0].artwork_url,
            "https://example.test/sayang.jpg"
        );
        assert_eq!(detail.tracks[0].artwork_colors, vec!["#aa1122"]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn albums_missing_artwork_includes_albums_missing_bg_color() {
        let base = std::env::temp_dir().join(format!(
            "amuseic-missing-bg-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let store = LibraryStore::new(Some(base.clone()));
        let album = LockupItem {
            id: "l.alb1".to_owned(),
            title: "Has Art No Bg".to_owned(),
            artwork_url: "https://example.test/art.jpg".to_owned(),
            bg_color: String::new(),
            ..Default::default()
        };
        store.save_albums(vec![album]);

        let song = TrackItem {
            id: "i.song1".to_owned(),
            album_id: "l.alb1".to_owned(),
            album_name: "Has Art No Bg".to_owned(),
            ..Default::default()
        };
        store.apply_daap_songs_sync(vec![(7001, song)], &[], true);

        let (lib_albums, _) = store.albums_missing_library_artwork();
        assert_eq!(lib_albums, vec!["l.alb1".to_owned()]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn uploaded_covers_without_a_color_are_not_fetched_again() {
        let base = temp_base("uploaded-no-color");
        let store = LibraryStore::new(Some(base.clone()));
        let covers = [
            (1, "l.uploaded", "https://a.blobstore.apple.com/cover"),
            (2, "l.catalog", "https://is1-ssl.mzstatic.com/a.webp"),
            (3, "l.none", ""),
        ];
        store.save_albums(
            covers
                .iter()
                .map(|(_, id, cover)| {
                    let mut album = sample_lockup(id, "library-albums");
                    album.artwork_url = (*cover).to_owned();
                    album.bg_color.clear();
                    album
                })
                .collect(),
        );
        let songs = covers.map(|(daap_id, album_id, _)| {
            let mut song = sample_track(&format!("i.{daap_id}"));
            song.album_id = album_id.into();
            (daap_id, song)
        });
        let (_, id_map) = store.apply_daap_songs_sync(songs.into(), &[], true);
        store.record_daap_commit(10, Some(id_map), None, "en-GB", 1_750_000_000, true);

        let mut from_daap: Vec<_> = store
            .albums_missing_daap_artwork()
            .into_iter()
            .map(|(album_id, _, _)| album_id)
            .collect();
        from_daap.sort();
        assert_eq!(from_daap, ["l.catalog", "l.none"]);

        let (albums, songs) = store.albums_missing_library_artwork();
        assert_eq!(albums, ["l.catalog", "l.none"]);
        assert_eq!(songs, ["i.2", "i.3"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_playlist_detail_from_db_resolves_library_subscribed_and_favorites_offline() {
        let base =
            std::env::temp_dir().join(format!("amuseic-local-playlist-db-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let store = LibraryStore::new(Some(base.clone()));

        let mut fav_song = sample_track("i.fav1");
        fav_song.title = "Fav Track".into();
        fav_song.is_favorited = true;
        fav_song.rating = 1;
        let mut reg_song = sample_track("i.reg2");
        reg_song.title = "Regular Track".into();
        let (_, id_map) = store.apply_daap_songs_sync(
            vec![(1, fav_song.clone()), (2, reg_song.clone())],
            &[],
            true,
        );

        let pl_normal = LockupItem {
            id: "p.pl1".into(),
            title: "My Mix".into(),
            kind: "library-playlists".into(),
            ..Default::default()
        };
        let pl_fav = LockupItem {
            id: "p.fav".into(),
            title: "Favourite Songs".into(),
            kind: "library-playlists".into(),
            is_favorite_songs: true,
            ..Default::default()
        };
        let (_, cmap) =
            store.apply_daap_containers_sync(vec![(10, 0, pl_normal), (11, 0, pl_fav)], &[], true);
        store.record_daap_commit(5, Some(id_map), Some(cmap), "en-GB", 1_750_000_000, true);

        let mut sub_map = HashMap::new();
        sub_map.insert(
            "987654".to_owned(),
            TrackItem {
                id: "987654".into(),
                catalog_id: "987654".into(),
                title: "Subscribed Track".into(),
                artist_name: "External Artist".into(),
                in_library: false,
                ..Default::default()
            },
        );
        store.merge_subscribed_playlist_songs(sub_map, true);

        // Subscribed songs must never pollute the main Songs tab.
        let all_songs = store.songs_all().expect("songs present");
        assert_eq!(all_songs.len(), 2);

        store.save_daap_container_membership(
            10,
            &[
                ContainerItemInput {
                    daap_id: 1,
                    track: TrackItem {
                        id: "i.fav1".into(),
                        contributor_id: "p.host".into(),
                        contributor_name: "Host".into(),
                        reactions: vec!["👍".into()],
                        ..Default::default()
                    },
                },
                ContainerItemInput {
                    daap_id: 0,
                    track: TrackItem {
                        id: "987654".into(),
                        ..Default::default()
                    },
                },
            ],
            &[PlaylistCollaborator {
                id: "p.host".into(),
                name: "Host".into(),
                handle: "@host".into(),
                artwork_url: String::new(),
                social_profile_url: String::new(),
                role: "Host".into(),
                is_host: true,
                is_pending: false,
            }],
        );

        // Detail cache is empty, yet local_playlist_detail_from_db resolves immediately from DB.
        assert!(
            store
                .get_detail(LibraryDetailKind::Playlist, "p.pl1", "en-GB")
                .is_none()
        );
        let page = store
            .local_playlist_detail_from_db("p.pl1")
            .expect("local playlist page");
        assert_eq!(page.title, "My Mix");
        assert_eq!(page.tracks.len(), 2);
        assert_eq!(page.tracks[0].title, "Fav Track");
        assert_eq!(page.tracks[0].contributor_name, "Host");
        assert_eq!(page.tracks[0].reactions, vec!["👍"]);
        assert_eq!(page.tracks[1].title, "Subscribed Track");
        assert_eq!(page.tracks[1].artist_name, "External Artist");
        assert!(!page.tracks[1].in_library);
        assert_eq!(page.collaborators.len(), 1);

        // Favourite Songs smart fallback resolves from favorited songs even with no container_item rows.
        let fav_page = store
            .local_playlist_detail_from_db("p.fav")
            .expect("favourite songs page");
        assert_eq!(fav_page.tracks.len(), 1);
        assert_eq!(fav_page.tracks[0].id, "i.fav1");

        let _ = std::fs::remove_dir_all(&base);
    }
}
