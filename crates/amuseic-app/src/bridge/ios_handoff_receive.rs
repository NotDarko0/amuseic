//! "Continue on AMuseic": the iOS Shortcut reads its queue by skipping through it, and sends
//! each song as it finds it. The first one starts playing here while the others arrive.
//!
//! Shortcuts has no song IDs, so songs are matched by name, album and duration.

use super::state::{
    current_locale, log_error, shared_client, shared_controller, shared_hls_backend,
    shared_library_store, wait_for_session_boot,
};
use amuseic_api::endpoints::fetch_catalog_songs_by_ids;
use amuseic_api::extended_endpoints::search_songs_for_playlist;
use amuseic_core::models::TrackItem;
use amuseic_musickit::media_item::MediaItem;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Versions of a song on different albums differ by less than this.
const DURATION_TOLERANCE_MS: u64 = 3_000;

#[derive(Default)]
struct Transfer {
    /// The next song goes after this one. `None` until a song is found.
    last_id: Option<String>,
    moved: usize,
}

static TRANSFER: Mutex<Option<Transfer>> = Mutex::const_new(None);

/// All values are text, the way Shortcuts writes them.
#[derive(Deserialize)]
struct SentSong {
    title: String,
    artist: String,
    album: String,
    duration: String,
    /// Only the first song has one, and it starts a new transfer.
    position: Option<String>,
}

/// Plays or queues one song. The reply has `moved`, the number of songs so far, and `missing`
/// if this one wasn't found. A reply with `error` instead ends the transfer.
pub(super) async fn receive(body: &[u8]) -> Value {
    add(body).await.unwrap_or_else(|error| {
        log_error("ios-handoff", &error);
        json!({ "error": error })
    })
}

async fn add(body: &[u8]) -> Result<Value, String> {
    let song: SentSong =
        serde_json::from_slice(body).map_err(|e| format!("Unreadable song: {e}"))?;
    if song.title.trim().is_empty() {
        return Err("The iPhone sent a song without a title.".to_owned());
    }
    wait_for_session_boot().await;

    let mut transfer = TRANSFER.lock().await;
    let mut position_ms = 0;
    if let Some(position) = &song.position {
        position_ms = parse_time_ms(position)
            .ok_or_else(|| format!("Unreadable playback position: {position:?}"))?;
        *transfer = Some(Transfer::default());
    }
    let transfer = transfer
        .as_mut()
        .ok_or("AMuseic was restarted. Run the shortcut again.")?;

    let Some(track) = find(&song).await? else {
        let missing = format!("{} - {}", song.title, song.artist);
        return Ok(json!({ "moved": transfer.moved, "missing": missing }));
    };
    let controller = shared_controller();
    let id = track.id.clone();
    if let Some(last_id) = &transfer.last_id {
        let snapshot = controller.snapshot().await;
        let slot = slot_after(&snapshot.queue, snapshot.current_index, last_id)
            .ok_or("The queue in AMuseic was replaced.")?;
        controller.insert_tracks_at(vec![track], slot).await;
    } else {
        let (storefront, lang) = current_locale();
        controller.set_locale(&storefront, &lang).await;
        controller
            .play_track_from(&track, position_ms)
            .await
            .map_err(|e| e.to_string())?;
    }
    transfer.last_id = Some(id);
    transfer.moved += 1;
    Ok(json!({ "moved": transfer.moved }))
}

/// Where the next song goes: before any Autoplay songs, and never among the played ones.
/// `None` if the user started something else.
fn slot_after(queue: &[Arc<MediaItem>], current_index: i32, last_id: &str) -> Option<usize> {
    let last = queue.iter().rposition(|item| item.id == last_id)?;
    let current = usize::try_from(current_index).unwrap_or(0);
    Some(last.max(current) + 1)
}

/// The library first, because it has uploads and the titles the user edited.
async fn find(song: &SentSong) -> Result<Option<TrackItem>, String> {
    let allow_explicit = shared_controller().allow_explicit_content();
    let playable = |t: &TrackItem| !t.is_unavailable && (allow_explicit || !t.is_explicit);

    let is_daap = shared_hls_backend().apple_store().is_signed_in();
    let mut library = shared_library_store().songs_titled(&song.title);
    library.retain(|t| playable(t) && (is_daap || !t.id.starts_with("daap.")));
    if let Some(track) = best_match(song, library) {
        return Ok(Some(track));
    }

    let client = shared_client();
    let (storefront, lang) = current_locale();
    let term = format!("{} {}", song.title, song.artist);
    let found = search_songs_for_playlist(client, &storefront, &lang, &term)
        .await
        .map_err(|e| {
            log_error("ios-handoff", &format!("search: {e}"));
            "Apple Music search failed. Try again in a minute."
        })?;
    let ids: Vec<String> = found
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    let mut tracks = fetch_catalog_songs_by_ids(client, &storefront, &lang, &ids).await;
    if tracks.is_empty() && !ids.is_empty() {
        return Err("Apple Music returned no song details.".to_owned());
    }
    let mut catalog: Vec<TrackItem> = ids.iter().filter_map(|id| tracks.remove(id)).collect();
    catalog.retain(playable);
    Ok(best_match(song, catalog))
}

/// The song with this title and artist, from the same album if possible. A song from another
/// album must have the same duration, or it could be a live version.
fn best_match(song: &SentSong, candidates: Vec<TrackItem>) -> Option<TrackItem> {
    let duration_ms = parse_time_ms(&song.duration).filter(|&ms| ms > 0);
    candidates
        .into_iter()
        .filter(|t| same_name(&t.title, &song.title) && same_name(&t.artist_name, &song.artist))
        .filter_map(|t| {
            let other_album = !same_name(&t.album_name, &song.album);
            let difference = duration_ms.map(|ms| ms.abs_diff(t.duration_ms));
            let same_length = difference.is_some_and(|ms| ms <= DURATION_TOLERANCE_MS);
            (!other_album || same_length).then_some((other_album, difference, t))
        })
        .min_by_key(|(other_album, difference, _)| (*other_album, *difference))
        .map(|(_, _, track)| track)
}

/// Ignores case and punctuation, such as straight and curly quotes.
fn same_name(a: &str, b: &str) -> bool {
    let letters = |name: &str| -> String {
        name.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let (left, right) = (letters(a), letters(b));
    if left.is_empty() || right.is_empty() {
        return a.trim() == b.trim();
    }
    left == right
}

/// Reads `83`, `83.4`, `83,4` or `1:23`. Shortcuts adds the song's title on a second line of
/// the playback position.
fn parse_time_ms(text: &str) -> Option<u64> {
    let line = text.lines().next()?.trim().replace(',', ".");
    let mut seconds = 0.0;
    for part in line.split(':') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return None;
        }
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
    }
    Some((seconds * 1000.0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(duration: &str) -> SentSong {
        SentSong {
            title: "Don't Stop".to_owned(),
            artist: "Band".to_owned(),
            album: "Studio".to_owned(),
            duration: duration.to_owned(),
            position: None,
        }
    }

    fn track(id: &str, title: &str, album: &str, duration_ms: u64) -> TrackItem {
        TrackItem {
            id: id.to_owned(),
            title: title.to_owned(),
            artist_name: "BAND".to_owned(),
            album_name: album.to_owned(),
            duration_ms,
            ..TrackItem::default()
        }
    }

    fn matched(duration: &str, candidates: Vec<TrackItem>) -> Option<String> {
        best_match(&sent(duration), candidates).map(|t| t.id)
    }

    #[test]
    fn times_are_read_in_every_form_shortcuts_may_write() {
        for (text, ms) in [
            ("51\nCheap", 51_000),
            ("83.5", 83_500),
            ("83,5", 83_500),
            ("1:23", 83_000),
            ("1:00:05", 3_605_000),
        ] {
            assert_eq!(parse_time_ms(text), Some(ms), "{text}");
        }
        for text in ["", "Cheap", "-1", "1:", "3 min"] {
            assert_eq!(parse_time_ms(text), None, "{text}");
        }
    }

    #[test]
    fn the_same_album_wins_over_a_closer_duration() {
        let candidates = vec![
            track("hits", "Don’t Stop", "Greatest Hits", 200_000),
            track("studio", "Don’t Stop", "Studio", 201_500),
        ];
        assert_eq!(matched("200", candidates).as_deref(), Some("studio"));
    }

    #[test]
    fn another_album_needs_the_same_duration() {
        let hits = || track("hits", "Don't Stop", "Greatest Hits", 201_000);
        let live = track("live", "Don't Stop", "Live", 260_000);
        assert_eq!(
            matched("200", vec![live.clone(), hits()]).as_deref(),
            Some("hits")
        );
        assert_eq!(matched("200", vec![live]), None);
        assert_eq!(matched("", vec![hits()]), None);
    }

    #[test]
    fn another_title_or_artist_never_matches() {
        let mut cover = track("cover", "Don't Stop", "Studio", 200_000);
        cover.artist_name = "Tribute".to_owned();
        let remix = track("remix", "Don't Stop (Remix)", "Studio", 200_000);
        assert_eq!(matched("200", vec![cover, remix]), None);
    }

    #[test]
    fn names_without_letters_are_compared_as_written() {
        assert!(same_name("???", " ???"));
        assert!(!same_name("???", "!!!"));
    }

    #[test]
    fn songs_go_before_autoplay_and_after_the_current_song() {
        let queue: Vec<Arc<MediaItem>> = ["1", "2", "auto1", "auto2"]
            .map(|id| {
                Arc::new(MediaItem {
                    id: id.to_owned(),
                    ..MediaItem::default()
                })
            })
            .to_vec();
        assert_eq!(slot_after(&queue, 0, "2"), Some(2));
        assert_eq!(slot_after(&queue, 2, "2"), Some(3));
        assert_eq!(slot_after(&queue, 0, "replaced"), None);
    }
}
