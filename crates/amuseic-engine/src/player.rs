use crate::library_sync::load_daap_playlist_detail;
use crate::page::offline_album_key;
use crate::platform::platform;
use crate::state::{
    save_persisted_playback_state, shared_cast_manager, shared_client, shared_controller,
    shared_hls_backend, shared_library_store, shared_runtime,
};
use amuseic_api::endpoints;
use amuseic_core::models::TrackItem;
use amuseic_musickit::controller::PlaybackSnapshot;
use amuseic_playback::widevine_cdm::WvdDeviceInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock, RwLock as StdRwLock};

pub fn apple_store_2fa_sender() -> &'static Mutex<Option<std::sync::mpsc::Sender<String>>> {
    static TX: OnceLock<Mutex<Option<std::sync::mpsc::Sender<String>>>> = OnceLock::new();
    TX.get_or_init(|| Mutex::new(None))
}

pub fn download_audio_quality_store() -> &'static StdRwLock<String> {
    static Q: OnceLock<StdRwLock<String>> = OnceLock::new();
    Q.get_or_init(|| StdRwLock::new("aac".to_owned()))
}

pub static DOWNLOAD_DOLBY_ATMOS: AtomicBool = AtomicBool::new(false);
pub static RESTRICT_MUSIC_VIDEOS: AtomicBool = AtomicBool::new(false);

pub fn is_music_video_track(t: &TrackItem) -> bool {
    matches!(
        t.kind.as_str(),
        "music-videos" | "library-music-videos" | "uploaded-videos"
    )
}

pub fn format_wvd_info(info: &WvdDeviceInfo) -> String {
    let label = [info.company_name.as_str(), info.model_name.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if label.is_empty() {
        format!("Widevine L{}", info.security_level)
    } else {
        format!("Widevine L{} ({label})", info.security_level)
    }
}

pub fn resolve_cast_inputs(
    snap: &PlaybackSnapshot,
) -> (
    amuseic_playback::CastTrackMetadata,
    Option<amuseic_playback::CastDirectSource>,
    bool,
) {
    let meta = amuseic_playback::CastTrackMetadata {
        title: snap.track_title.clone(),
        artist: snap.track_artist.clone(),
        album: snap.track_album.clone(),
        artwork_url: snap.track_artwork_url.clone(),
        duration_ms: snap.duration_ms,
        is_video: snap.is_video,
    };
    if snap.is_video && !snap.video_url.trim().is_empty() {
        let lan_ip = amuseic_playback::cast::detect_lan_ipv4();
        let lan_url = snap
            .video_url
            .replace("http://127.0.0.1:", &format!("http://{lan_ip}:"))
            .replace("http://localhost:", &format!("http://{lan_ip}:"));
        let ctype = if lan_url.contains(".m3u8") {
            "application/vnd.apple.mpegurl"
        } else {
            "video/mp4"
        };
        return (
            meta,
            Some(amuseic_playback::CastDirectSource::DirectUrl {
                url: lan_url,
                content_type: ctype.to_owned(),
                is_live: false,
            }),
            false,
        );
    }
    let backend = shared_hls_backend();
    let sing_on = backend.sing_engine().is_enabled();
    let direct_source = if sing_on {
        None
    } else {
        backend.current_cast_source()
    };
    (meta, direct_source, sing_on)
}

pub fn spawn_cast_sing_refresh() {
    let cast = Arc::clone(shared_cast_manager());
    if !cast.is_active() {
        return;
    }
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        let snap = ctrl.snapshot().await;
        let (meta, direct_source, sing_on) = resolve_cast_inputs(&snap);
        cast.update_track(meta, direct_source, sing_on, snap.position_ms)
            .await;
    });
}

pub fn parse_track_from_payload(val: &serde_json::Value) -> Option<TrackItem> {
    if let Ok(t) = serde_json::from_value::<TrackItem>(val.clone())
        && (!t.id.is_empty() || !t.preview_url.is_empty())
    {
        return Some(t);
    }
    None
}

pub async fn resolve_tracks_from_payload_json(
    payload_str: &str,
    sf: &str,
    lang: &str,
) -> Result<(Vec<TrackItem>, Option<String>, Option<String>), String> {
    let val: serde_json::Value =
        serde_json::from_str(payload_str).map_err(|e| format!("invalid payload: {e}"))?;
    if val.is_array() {
        let tracks: Vec<TrackItem> =
            serde_json::from_value(val).map_err(|e| format!("invalid tracks payload: {e}"))?;
        return Ok((tracks, None, None));
    }
    let kind = val
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let id = val
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let payload_title = val
        .get("title")
        .or_else(|| val.get("name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let has_full_track_fields = val.get("preview_url").and_then(|v| v.as_str()).is_some()
        || val.get("track_number").is_some();
    if has_full_track_fields
        && let Some(t) = parse_track_from_payload(&val)
        && (!t.preview_url.is_empty() || !t.id.is_empty())
    {
        return Ok((vec![t], None, None));
    }

    if !id.is_empty() && kind == "downloaded-albums" {
        let mut album_tracks: Vec<TrackItem> = shared_controller()
            .list_downloaded_tracks()
            .into_iter()
            .filter(|t| offline_album_key(t) == id)
            .collect();
        album_tracks.sort_by(|a, b| {
            a.disc_number
                .cmp(&b.disc_number)
                .then_with(|| a.track_number.cmp(&b.track_number))
                .then_with(|| a.title.cmp(&b.title))
        });
        return Ok((album_tracks, Some(id), payload_title));
    }

    if !id.is_empty() && !kind.is_empty() {
        let is_daap = shared_hls_backend().apple_store().is_signed_in();
        let context_title = (!matches!(
            kind.as_str(),
            "songs" | "library-songs" | "music-videos" | "library-music-videos" | "uploaded-videos"
        ))
        .then_some(payload_title)
        .flatten();

        if is_daap {
            match kind.as_str() {
                "library-albums" => {
                    if let Some(page) = shared_library_store().local_album_detail(&id) {
                        return Ok((page.tracks, Some(id), context_title.or(Some(page.title))));
                    }
                    return Err(format!(
                        "Library album '{id}' not found in local DAAP cache"
                    ));
                }
                "library-artists" => {
                    if let Some(page) = shared_library_store().local_artist_detail(&id) {
                        return Ok((page.tracks, Some(id), context_title.or(Some(page.title))));
                    }
                    return Err(format!(
                        "Library artist '{id}' not found in local DAAP cache"
                    ));
                }
                "library-playlists" => {
                    let page = load_daap_playlist_detail(shared_client(), sf, lang, &id).await?;
                    return Ok((page.tracks, Some(id), context_title.or(Some(page.title))));
                }
                "library-songs" => {
                    if let Some(found) = shared_library_store().song(&id) {
                        return Ok((vec![found], Some(id), context_title));
                    }
                    return Err(format!("Library song '{id}' not found in local DAAP cache"));
                }
                "library-music-videos" => {
                    if let Some(mv_page) = shared_library_store().music_videos_page()
                        && let Some(found) = mv_page.tracks.iter().find(|t| {
                            t.id == id || (!t.catalog_id.is_empty() && t.catalog_id == id)
                        })
                    {
                        return Ok((vec![found.clone()], Some(id), context_title));
                    }
                    return Err(format!(
                        "Library music video '{id}' not found in local DAAP cache"
                    ));
                }
                _ => {}
            }
        }

        let tracks = endpoints::fetch_container_tracks(shared_client(), sf, lang, &kind, &id)
            .await
            .map_err(|e| e.to_string())?;
        return Ok((tracks, Some(id), context_title));
    }
    Err("missing playable id or track payload".into())
}

pub fn parse_queue_indices(raw: &str) -> Vec<usize> {
    raw.split(',')
        .filter_map(|part| part.trim().parse::<usize>().ok())
        .collect()
}

pub fn save_playback_state() {
    let ctrl = Arc::clone(shared_controller());
    if let Ok(state) = shared_runtime().block_on(async move {
        tokio::time::timeout(
            std::time::Duration::from_millis(800),
            ctrl.export_persisted_state(),
        )
        .await
    }) {
        save_persisted_playback_state(&state);
    }
}

pub fn toggle_play() {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        let _ = ctrl.toggle_play().await;
    });
}

pub fn pause_playback() {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        let _ = ctrl.pause().await;
    });
}

pub fn next_track() {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        let _ = ctrl.next().await;
    });
}

pub fn previous_track() {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        let _ = ctrl.previous().await;
    });
}

pub fn seek_ms(target: u64) {
    let ctrl = Arc::clone(shared_controller());
    let cast = Arc::clone(shared_cast_manager());
    shared_runtime().spawn(async move {
        let _ = ctrl.seek_ms(target).await;
        cast.seek(target).await;
    });
}

pub fn set_volume_level(volume: f64) {
    let ctrl = Arc::clone(shared_controller());
    let cast = Arc::clone(shared_cast_manager());
    shared_runtime().spawn(async move {
        let _ = ctrl.set_volume(volume as f32).await;
        cast.set_volume(volume as f32).await;
    });
}

pub fn toggle_mute() {
    let ctrl = Arc::clone(shared_controller());
    let cast = Arc::clone(shared_cast_manager());
    shared_runtime().spawn(async move {
        let _ = ctrl.toggle_mute().await;
        let snap = ctrl.snapshot().await;
        cast.set_muted(snap.is_muted).await;
    });
}

pub fn toggle_shuffle() {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        ctrl.toggle_shuffle().await;
    });
}

pub fn cycle_repeat() {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        ctrl.cycle_repeat().await;
    });
}

pub fn toggle_autoplay() {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        ctrl.toggle_autoplay().await;
    });
}

pub fn play_queue_index(index: usize) {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        let _ = ctrl.play_queue_index(index).await;
    });
}

pub fn remove_queue_item(index: usize) {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        ctrl.remove_queue_item(index).await;
    });
}

pub fn remove_queue_items(indices: Vec<usize>) {
    if indices.is_empty() {
        return;
    }
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        ctrl.remove_queue_items(&indices).await;
    });
}

pub fn move_queue_items(indices: Vec<usize>, slot: usize) {
    if indices.is_empty() {
        return;
    }
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        ctrl.move_queue_items(&indices, slot).await;
    });
}

pub fn clear_queue() {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        ctrl.clear_upcoming_queue().await;
    });
}

pub fn clear_history() {
    let ctrl = Arc::clone(shared_controller());
    shared_runtime().spawn(async move {
        ctrl.clear_history().await;
    });
}

pub fn init_sing_model(path: &Path) {
    if let Err(err) = shared_hls_backend().register_sing_model_path(path) {
        eprintln!("[amuseic-sing] failed to register Sing model: {err}");
    }
}

pub const SING_ONNX_URL: &str = "https://github.com/ibratabian17/download-mirror/releases/download/htdemucs/htdemucs_fp16_v2.onnx";
#[cfg(target_os = "macos")]
pub const SING_COREML_ZIP_URL: &str = "https://github.com/ibratabian17/download-mirror/releases/download/htdemucs/htdemucs_fp16_v2.mlmodelc.zip";
pub const SING_UVR_ONNX_URL: &str =
    "https://github.com/ibratabian17/download-mirror/releases/download/uvr/UVR-MDX-NET-Voc_FT.onnx";
#[cfg(target_os = "macos")]
pub const SING_UVR_COREML_ZIP_URL: &str = "https://github.com/ibratabian17/download-mirror/releases/download/uvr/UVR-MDX-NET-Voc_FT.mlmodelc.zip";
pub const SING_UVR_ONNX_FILENAME: &str = "UVR-MDX-NET-Voc_FT.onnx";
pub const SING_UVR_COREML_DIRNAME: &str = "UVR-MDX-NET-Voc_FT.mlmodelc";

pub fn friendly_sing_ready_label(kind: amuseic_playback::SingModelKind) -> &'static str {
    match kind {
        amuseic_playback::SingModelKind::UvrMdxNet => "Ready (UVR)",
        amuseic_playback::SingModelKind::HtDemucs => "Ready (HTDemucs)",
    }
}

pub fn sing_cache_dir() -> PathBuf {
    platform().cache_dir.clone()
}

#[cfg(target_os = "macos")]
pub async fn prewarm_mlmodelc_subprocess(mlmodelc_dir: &Path) -> Result<(), String> {
    let dir = mlmodelc_dir.to_path_buf();
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let status = tokio::task::spawn_blocking(move || {
        std::process::Command::new(exe)
            .arg("--compile-sing-model")
            .arg(&dir)
            .status()
    })
    .await
    .map_err(|e| format!("spawn_blocking: {e}"))?
    .map_err(|e| format!("compile subprocess: {e}"))?;

    if !status.success() {
        return Err(format!("compile helper exited with {status}"));
    }
    let _ = std::fs::write(mlmodelc_dir.join(".e5_warmed"), b"1");
    shared_hls_backend()
        .register_sing_model_path(mlmodelc_dir)
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub async fn download_sing_model(
    cache_dir: &Path,
    model_kind: amuseic_playback::SingModelKind,
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] want_ane: bool,
    on_progress: &(impl Fn(f64, String) + Send + Sync),
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| format!("create cache dir: {e}"))?;
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .read_timeout(std::time::Duration::from_secs(30))
        .user_agent("amuseic-app/0.1")
        .build()
        .map_err(|e| format!("http client: {e}"))?;

    #[cfg(target_os = "macos")]
    if want_ane {
        let (zip_url, mlmodelc_name) = match model_kind {
            amuseic_playback::SingModelKind::UvrMdxNet => {
                (SING_UVR_COREML_ZIP_URL, SING_UVR_COREML_DIRNAME)
            }
            amuseic_playback::SingModelKind::HtDemucs => {
                (SING_COREML_ZIP_URL, "htdemucs_fp16_v2.mlmodelc")
            }
        };
        let zip_part = cache_dir.join(format!("{mlmodelc_name}.zip.part"));
        let zip_dst = cache_dir.join(format!("{mlmodelc_name}.zip"));
        let mlmodelc_dir = cache_dir.join(mlmodelc_name);
        if let Ok(resp) = http.get(zip_url).send().await
            && resp.status().is_success()
        {
            stream_response_to_file(resp, &zip_part, on_progress).await?;
            std::fs::rename(&zip_part, &zip_dst).map_err(|e| format!("rename zip: {e}"))?;
            let _ = std::fs::remove_dir_all(&mlmodelc_dir);
            let cache_dir_owned = cache_dir.to_path_buf();
            let zip_dst_owned = zip_dst.clone();
            let ok = tokio::task::spawn_blocking(move || {
                std::process::Command::new("/usr/bin/ditto")
                    .arg("-xk")
                    .arg(&zip_dst_owned)
                    .arg(&cache_dir_owned)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            })
            .await
            .unwrap_or(false);
            let _ = std::fs::remove_file(&zip_dst);
            if ok && mlmodelc_dir.is_dir() {
                on_progress(0.95, "Setting up for first use...".to_owned());
                prewarm_mlmodelc_subprocess(&mlmodelc_dir).await?;
                return Ok(mlmodelc_dir);
            }
        }
    }

    let (onnx_url, onnx_name) = match model_kind {
        amuseic_playback::SingModelKind::UvrMdxNet => (SING_UVR_ONNX_URL, SING_UVR_ONNX_FILENAME),
        amuseic_playback::SingModelKind::HtDemucs => (SING_ONNX_URL, "htdemucs_fp16_v2.onnx"),
    };
    let onnx_part = cache_dir.join(format!("{onnx_name}.part"));
    let onnx_dst = cache_dir.join(onnx_name);
    let resp = http
        .get(onnx_url)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    stream_response_to_file(resp, &onnx_part, on_progress).await?;
    std::fs::rename(&onnx_part, &onnx_dst).map_err(|e| format!("rename onnx: {e}"))?;
    shared_hls_backend()
        .register_sing_model_path(&onnx_dst)
        .map_err(|e| e.to_string())?;
    Ok(onnx_dst)
}

pub async fn stream_response_to_file(
    mut resp: reqwest::Response,
    part_path: &Path,
    on_progress: &(impl Fn(f64, String) + Send + Sync),
) -> Result<(), String> {
    use std::io::Write;
    let total = resp.content_length().unwrap_or(0);
    let mut file = std::fs::File::create(part_path).map_err(|e| format!("create file: {e}"))?;
    let mut downloaded: u64 = 0;
    let mut last_pct: i32 = -1;
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("read chunk: {e}"))? {
        file.write_all(&chunk)
            .map_err(|e| format!("write file: {e}"))?;
        downloaded += chunk.len() as u64;
        if let Some(ratio) = (downloaded * 100).checked_div(total) {
            let pct = ratio.min(100) as i32;
            if pct != last_pct {
                last_pct = pct;
                let frac = (downloaded as f64) / (total as f64);
                on_progress(frac, format!("Downloading {pct}%..."));
            }
        }
    }
    file.flush().map_err(|e| format!("flush file: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_queue_indices_ignores_invalid_and_whitespace() {
        assert_eq!(parse_queue_indices("0, 2, bad, -1, 5"), vec![0, 2, 5]);
        assert!(parse_queue_indices("").is_empty());
    }

    #[test]
    fn format_wvd_info_handles_labels() {
        let info = WvdDeviceInfo {
            security_level: 3,
            company_name: "Google".into(),
            model_name: "Emulator".into(),
            device_name: String::new(),
            source_label: String::new(),
        };
        assert_eq!(format_wvd_info(&info), "Widevine L3 (Google Emulator)");
    }

    #[test]
    fn is_music_video_track_matches_video_kinds() {
        let mv = TrackItem {
            kind: "music-videos".into(),
            ..Default::default()
        };
        let song = TrackItem {
            kind: "songs".into(),
            ..Default::default()
        };
        assert!(is_music_video_track(&mv));
        assert!(!is_music_video_track(&song));
    }
}
