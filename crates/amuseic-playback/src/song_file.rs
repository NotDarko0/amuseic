//! Reads a local song file for an upload to the cloud library.

use amuseic_apple_auth::{SongUpload, SongUploadFormat};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_MP3};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::{FORMAT_ID_ISOMP4, FORMAT_ID_MP3};
use symphonia::core::formats::{FormatOptions, FormatReader, Track, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{
    MetadataOptions, MetadataRevision, StandardTag, StandardVisualKey, Visual,
};

/// Apple's limits for a song in the cloud library.
const MAX_BYTES: u64 = 200_000_000;
const MAX_DURATION_MS: u64 = 2 * 60 * 60 * 1000;

const SONG_EXTENSIONS: [&str; 12] = [
    "mp3", "m4a", "flac", "wav", "aiff", "aif", "ogg", "opus", "wma", "aac", "alac", "caf",
];

#[derive(Debug, thiserror::Error)]
pub enum SongFileError {
    #[error("unsupported audio format or FFmpeg is unavailable to convert it")]
    Unsupported,
    #[error("the song is over 200 MB or 2 hours")]
    TooLarge,
    #[error("{0}")]
    Unreadable(String),
}

pub struct SongFile {
    pub upload: SongUpload,
    /// The embedded cover, which Apple takes separately from the song.
    pub cover: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct FolderSongs {
    pub songs: Vec<PathBuf>,
    pub unreadable: Vec<(PathBuf, std::io::Error)>,
}

/// Lists the songs in a folder and its subfolders by path, recognized by their extension.
pub fn find_song_files(folder: &Path) -> FolderSongs {
    let mut found = FolderSongs::default();
    collect_song_files(folder, &mut found);
    found.songs.sort();
    found
}

fn collect_song_files(folder: &Path, found: &mut FolderSongs) {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(err) => {
            found.unreadable.push((folder.to_path_buf(), err));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                found.unreadable.push((folder.to_path_buf(), err));
                return;
            }
        };
        // Also skips the `._` companions macOS writes next to files on other file systems.
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        match entry.file_type() {
            // False for a link to a folder, which could lead back here.
            Ok(kind) if kind.is_dir() => collect_song_files(&path, found),
            Ok(_) if has_song_extension(&path) && path.is_file() => found.songs.push(path),
            Ok(_) => {}
            Err(err) => found.unreadable.push((path, err)),
        }
    }
}

fn has_song_extension(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        SONG_EXTENSIONS
            .iter()
            .any(|song| ext.eq_ignore_ascii_case(song))
    })
}

pub fn read_song_file(path: &Path) -> Result<SongFile, SongFileError> {
    let unreadable = |err: std::io::Error| SongFileError::Unreadable(err.to_string());
    let file_name = path
        .file_name()
        .ok_or_else(|| SongFileError::Unreadable("not a file".into()))?
        .to_string_lossy();
    let meta = std::fs::metadata(path).map_err(unreadable)?;
    if meta.len() <= MAX_BYTES {
        match parse(&file_name, std::fs::read(path).map_err(unreadable)?) {
            Err(SongFileError::Unsupported) => {}
            result => return result,
        }
    }

    if has_video(path) {
        return Err(SongFileError::Unsupported);
    }

    let original_meta = extract_metadata_and_cover(path);
    let converted = transcode_to_m4a(path)?;
    if converted.len() as u64 > MAX_BYTES {
        return Err(SongFileError::TooLarge);
    }

    let stem = Path::new(file_name.as_ref())
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "song".to_owned());
    let converted_name = format!("{stem}.m4a");
    let mut song = parse(&converted_name, converted)?;
    if let Some((tags, cover)) = original_meta {
        merge_missing_tags(&mut song.upload, &tags);
        if song.cover.is_none() {
            song.cover = cover;
        }
    }
    if song.upload.title.trim().is_empty() {
        song.upload.title = stem;
    }
    Ok(song)
}

/// Opens a song from disk. `None` when Symphonia cannot read its format.
fn open_reader(path: &Path) -> Option<Box<dyn FormatReader>> {
    let file = std::fs::File::open(path).ok()?;
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let source = MediaSourceStream::new(Box::new(file), Default::default());
    symphonia::default::get_probe()
        .probe(
            &hint,
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .ok()
}

fn is_video(track: &Track) -> bool {
    matches!(track.codec_params, Some(CodecParameters::Video(_)))
}

/// Asks FFmpeg too, which reads containers that Symphonia does not.
fn has_video(path: &Path) -> bool {
    open_reader(path).is_some_and(|reader| reader.tracks().iter().any(is_video))
        || crate::cast::tv_ffmpeg::find_ffmpeg()
            .is_some_and(|ffmpeg| ffmpeg_finds_video(ffmpeg, path))
}

fn ffmpeg_command(ffmpeg: &Path) -> std::process::Command {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(ffmpeg);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

fn ffmpeg_finds_video(ffmpeg: &Path, path: &Path) -> bool {
    // `V` leaves out embedded covers, and FFmpeg fails when no stream matches.
    ffmpeg_command(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:V:0", "-c", "copy", "-frames:v", "1"])
        .args(["-f", "null", "-"])
        .status()
        .is_ok_and(|status| status.success())
}

#[derive(Default)]
struct ExtractedTags {
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    genre: String,
    composer: String,
    comment: String,
    year: u16,
    track_number: u16,
    track_count: u16,
    disc_number: u16,
    disc_count: u16,
    compilation: bool,
}

fn extract_metadata_and_cover(path: &Path) -> Option<(ExtractedTags, Option<Vec<u8>>)> {
    let mut reader = open_reader(path)?;
    let mut metadata_log = reader.metadata();
    let metadata = metadata_log.skip_to_latest()?;
    let mut dummy = SongUpload {
        file_name: String::new(),
        format: SongUploadFormat::M4a,
        audio: Vec::new(),
        duration_ms: 0,
        sample_rate: 0,
        bit_rate_kbps: 0,
        title: String::new(),
        artist: String::new(),
        album: String::new(),
        album_artist: String::new(),
        genre: String::new(),
        composer: String::new(),
        comment: String::new(),
        year: 0,
        track_number: 0,
        track_count: 0,
        disc_number: 0,
        disc_count: 0,
        compilation: false,
    };
    apply_tags(&mut dummy, metadata);
    let cover = front_cover(metadata);
    Some((
        ExtractedTags {
            title: dummy.title,
            artist: dummy.artist,
            album: dummy.album,
            album_artist: dummy.album_artist,
            genre: dummy.genre,
            composer: dummy.composer,
            comment: dummy.comment,
            year: dummy.year,
            track_number: dummy.track_number,
            track_count: dummy.track_count,
            disc_number: dummy.disc_number,
            disc_count: dummy.disc_count,
            compilation: dummy.compilation,
        },
        cover,
    ))
}

fn merge_missing_tags(target: &mut SongUpload, src: &ExtractedTags) {
    if !src.title.trim().is_empty() {
        target.title = src.title.clone();
    }
    if target.artist.is_empty() && !src.artist.is_empty() {
        target.artist = src.artist.clone();
    }
    if target.album.is_empty() && !src.album.is_empty() {
        target.album = src.album.clone();
    }
    if target.album_artist.is_empty() && !src.album_artist.is_empty() {
        target.album_artist = src.album_artist.clone();
    }
    if target.genre.is_empty() && !src.genre.is_empty() {
        target.genre = src.genre.clone();
    }
    if target.composer.is_empty() && !src.composer.is_empty() {
        target.composer = src.composer.clone();
    }
    if target.comment.is_empty() && !src.comment.is_empty() {
        target.comment = src.comment.clone();
    }
    if target.year == 0 && src.year != 0 {
        target.year = src.year;
    }
    if target.track_number == 0 && src.track_number != 0 {
        target.track_number = src.track_number;
    }
    if target.track_count == 0 && src.track_count != 0 {
        target.track_count = src.track_count;
    }
    if target.disc_number == 0 && src.disc_number != 0 {
        target.disc_number = src.disc_number;
    }
    if target.disc_count == 0 && src.disc_count != 0 {
        target.disc_count = src.disc_count;
    }
    if !target.compilation && src.compilation {
        target.compilation = true;
    }
}

struct TempFileGuard(std::path::PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn target_aac_sample_rate(src_sr: Option<u32>) -> Option<u32> {
    let sr = src_sr?;
    if sr <= 48_000 {
        return None;
    }
    if sr % 44_100 == 0 {
        Some(44_100)
    } else {
        Some(48_000)
    }
}

fn probe_source_sample_rate(path: &Path) -> Option<u32> {
    let reader = open_reader(path)?;
    let track = reader.default_track(TrackType::Audio)?;
    let params = track.codec_params.as_ref()?.audio()?;
    params.sample_rate.filter(|r| *r > 0)
}

#[cfg(target_os = "macos")]
fn decode_to_f32_wav(input: &Path, wav_out: &Path) -> Option<u32> {
    use std::io::{BufWriter, Seek, SeekFrom, Write};

    let mut reader = open_reader(input)?;
    let track = reader.default_track(TrackType::Audio)?;
    let track_id = track.id;
    let params = track.codec_params.as_ref()?.audio()?.clone();
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .ok()?;

    let out_file = std::fs::File::create(wav_out).ok()?;
    let mut writer = BufWriter::new(out_file);
    writer.write_all(&[0u8; 44]).ok()?;

    let mut sample_buf: Vec<f32> = Vec::new();
    let mut pcm_bytes: Vec<u8> = Vec::new();
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut data_bytes: u64 = 0;

    loop {
        let pkt = match reader.next_packet() {
            Ok(Some(pkt)) => pkt,
            Ok(None) => break,
            Err(SymphoniaError::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(_) => return None,
        };
        if pkt.track_id != track_id {
            continue;
        }
        let Ok(decoded) = decoder.decode(&pkt) else {
            continue;
        };
        if decoded.frames() == 0 {
            continue;
        }
        let spec = decoded.spec();
        if channels == 0 {
            let ch = spec.channels().count();
            let sr = spec.rate();
            if ch == 0 || ch > 8 || sr == 0 {
                return None;
            }
            channels = ch as u16;
            sample_rate = sr;
        }
        decoded.copy_to_vec_interleaved(&mut sample_buf);
        pcm_bytes.clear();
        pcm_bytes.reserve(sample_buf.len() * 4);
        for &s in &sample_buf {
            pcm_bytes.extend_from_slice(&s.to_le_bytes());
        }
        data_bytes = data_bytes.checked_add(pcm_bytes.len() as u64)?;
        if data_bytes > u32::MAX as u64 - 36 {
            return None;
        }
        writer.write_all(&pcm_bytes).ok()?;
    }

    if channels == 0 || sample_rate == 0 || data_bytes == 0 {
        return None;
    }

    writer.flush().ok()?;
    let mut out_file = writer.into_inner().ok()?;
    out_file.seek(SeekFrom::Start(0)).ok()?;

    let block_align = channels * 4;
    let byte_rate = sample_rate * u32::from(block_align);
    let data_len = data_bytes as u32;
    let riff_len = 36u32.checked_add(data_len)?;

    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&riff_len.to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&3u16.to_le_bytes()); // IEEE float
    header[22..24].copy_from_slice(&channels.to_le_bytes());
    header[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    header[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    header[32..34].copy_from_slice(&block_align.to_le_bytes());
    header[34..36].copy_from_slice(&32u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_len.to_le_bytes());
    out_file.write_all(&header).ok()?;
    out_file.flush().ok()?;
    Some(sample_rate)
}

#[cfg(target_os = "macos")]
fn run_afconvert(input: &Path, out_path: &Path, target_sr: Option<u32>) -> Option<Vec<u8>> {
    use std::process::{Command, Stdio};

    let data_fmt = match target_sr {
        Some(sr) => format!("aac@{sr}"),
        None => "aac".to_owned(),
    };

    // 1. Apple CoreAudio True VBR max quality (TVBR 127) with mastering SRC (`bats`).
    // 2. Fallback to Constrained VBR 320 kbps if TVBR fails or exceeds Apple's 200 MB limit.
    // 3. Fallback to Constrained VBR 256 kbps for very long tracks (> ~80 min).
    let profiles: [&[&str]; 3] = [
        &[
            "-s",
            "3",
            "-ue",
            "vbrq",
            "127",
            "-q",
            "127",
            "--src-complexity",
            "bats",
            "-r",
            "127",
        ],
        &[
            "-s",
            "2",
            "-b",
            "320000",
            "-q",
            "127",
            "--src-complexity",
            "bats",
            "-r",
            "127",
        ],
        &[
            "-s",
            "2",
            "-b",
            "256000",
            "-q",
            "127",
            "--src-complexity",
            "bats",
            "-r",
            "127",
        ],
    ];

    for profile in profiles {
        let _ = std::fs::remove_file(out_path);
        let status = Command::new("/usr/bin/afconvert")
            .args(["-f", "m4af", "-d", &data_fmt])
            .args(profile)
            .arg(input)
            .arg(out_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Ok(status) = status
            && status.success()
            && let Ok(bytes) = std::fs::read(out_path)
            && !bytes.is_empty()
            && bytes.len() as u64 <= MAX_BYTES
        {
            return Some(bytes);
        }
    }
    None
}

#[derive(Clone, Copy)]
enum FfmpegAacEncoder {
    #[cfg(target_os = "macos")]
    AudioToolbox,
    LibFdkAac,
    NativeAac,
}

fn detect_best_aac_encoder(ffmpeg: &Path) -> FfmpegAacEncoder {
    use std::process::Stdio;
    use std::sync::OnceLock;

    static ENCODER: OnceLock<FfmpegAacEncoder> = OnceLock::new();
    *ENCODER.get_or_init(|| {
        let out = ffmpeg_command(ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .stdout(Stdio::piped())
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();

        #[cfg(target_os = "macos")]
        if out.contains(" aac_at ") {
            return FfmpegAacEncoder::AudioToolbox;
        }
        if out.contains(" libfdk_aac ") {
            return FfmpegAacEncoder::LibFdkAac;
        }
        FfmpegAacEncoder::NativeAac
    })
}

fn run_ffmpeg_transcode(
    ffmpeg: &Path,
    input: &Path,
    out_path: &Path,
    target_sr: Option<u32>,
) -> Option<Vec<u8>> {
    let encoder = detect_best_aac_encoder(ffmpeg);
    let profiles: Vec<Vec<&str>> = match encoder {
        #[cfg(target_os = "macos")]
        FfmpegAacEncoder::AudioToolbox => vec![
            vec!["-c:a", "aac_at", "-aac_at_mode", "vbr", "-q:a", "14"],
            vec!["-c:a", "aac_at", "-aac_at_mode", "cvbr", "-b:a", "320k"],
            vec!["-c:a", "aac_at", "-aac_at_mode", "cvbr", "-b:a", "256k"],
        ],
        FfmpegAacEncoder::LibFdkAac => vec![
            vec!["-c:a", "libfdk_aac", "-vbr", "5", "-afterburner", "1"],
            vec!["-c:a", "libfdk_aac", "-b:a", "320k", "-afterburner", "1"],
            vec!["-c:a", "libfdk_aac", "-b:a", "256k", "-afterburner", "1"],
        ],
        FfmpegAacEncoder::NativeAac => vec![
            vec!["-c:a", "aac", "-b:a", "320k", "-aac_coder", "twoloop"],
            vec!["-c:a", "aac", "-b:a", "256k", "-aac_coder", "twoloop"],
        ],
    };

    for profile in &profiles {
        let _ = std::fs::remove_file(out_path);
        let mut cmd = ffmpeg_command(ffmpeg);
        cmd.args(["-v", "error", "-y", "-i"])
            .arg(input)
            .args(["-map", "0:a:0", "-vn", "-sn", "-dn"]);
        if let Some(sr) = target_sr {
            cmd.args(["-ar", &sr.to_string()]);
        }
        cmd.args(profile)
            .args(["-movflags", "+faststart"])
            .arg(out_path);
        if let Ok(status) = cmd.status()
            && status.success()
            && let Ok(bytes) = std::fs::read(out_path)
            && !bytes.is_empty()
            && bytes.len() as u64 <= MAX_BYTES
        {
            return Some(bytes);
        }
    }
    None
}

fn transcode_to_m4a(input: &Path) -> Result<Vec<u8>, SongFileError> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let out_path =
        std::env::temp_dir().join(format!("amuseic-upload-{}-{id}.m4a", std::process::id()));
    let _guard = TempFileGuard(out_path.clone());
    let target_sr = target_aac_sample_rate(probe_source_sample_rate(input));

    // On macOS, prefer Apple's native CoreAudio AAC encoder (`afconvert`) first:
    // it requires no FFmpeg installation and produces mastering-grade TVBR AAC.
    #[cfg(target_os = "macos")]
    {
        if let Some(bytes) = run_afconvert(input, &out_path, target_sr) {
            return Ok(bytes);
        }
        // Fallback: decode losslessly to 32-bit float WAV via Symphonia, then encode with CoreAudio.
        let wav_path =
            std::env::temp_dir().join(format!("amuseic-upload-{}-{id}.wav", std::process::id()));
        let _wav_guard = TempFileGuard(wav_path.clone());
        if let Some(sr) = decode_to_f32_wav(input, &wav_path)
            && let Some(bytes) =
                run_afconvert(&wav_path, &out_path, target_aac_sample_rate(Some(sr)))
        {
            return Ok(bytes);
        }
    }

    if let Some(ffmpeg) = crate::cast::tv_ffmpeg::find_ffmpeg()
        && let Some(bytes) = run_ffmpeg_transcode(ffmpeg, input, &out_path, target_sr)
    {
        return Ok(bytes);
    }

    Err(SongFileError::Unsupported)
}

fn parse(file_name: &str, audio: Vec<u8>) -> Result<SongFile, SongFileError> {
    if audio.len() as u64 > MAX_BYTES {
        return Err(SongFileError::TooLarge);
    }
    let source = MediaSourceStream::new(Box::new(Cursor::new(audio.clone())), Default::default());
    let mut reader = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|_| SongFileError::Unsupported)?;
    if reader.tracks().iter().any(is_video) {
        return Err(SongFileError::Unsupported);
    }
    let track = reader
        .default_track(TrackType::Audio)
        .ok_or(SongFileError::Unsupported)?;
    let track_id = track.id;
    let time_base = track.time_base;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or(SongFileError::Unsupported)?;
    let format = match (reader.format_info().format, params.codec) {
        (FORMAT_ID_MP3, CODEC_ID_MP3) => SongUploadFormat::Mp3,
        (FORMAT_ID_ISOMP4, CODEC_ID_AAC) => SongUploadFormat::M4a,
        _ => return Err(SongFileError::Unsupported),
    };
    // An MP4 file cannot name a rate over 65535 Hz, so 96 kHz AAC reports a wrong one there.
    let decoder_rate = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .ok()
        .and_then(|decoder| decoder.codec_params().sample_rate);
    let sample_rate = params
        .sample_rate
        .max(decoder_rate)
        .filter(|rate| *rate > 0)
        .ok_or_else(|| SongFileError::Unreadable("no sample rate".into()))?;

    let (audio_bytes, ticks) = measure(reader.as_mut(), track_id)?;
    let duration_ms = time_base
        .and_then(|base| base.calc_duration(ticks.into()))
        .and_then(|time| u64::try_from(time.as_millis()).ok())
        .filter(|ms| *ms > 0)
        .ok_or_else(|| SongFileError::Unreadable("no audio".into()))?;
    if duration_ms > MAX_DURATION_MS {
        return Err(SongFileError::TooLarge);
    }

    let title = Path::new(file_name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut upload = SongUpload {
        file_name: file_name.to_owned(),
        format,
        audio,
        duration_ms,
        sample_rate,
        bit_rate_kbps: u32::try_from((audio_bytes * 8 + duration_ms / 2) / duration_ms)
            .unwrap_or(u32::MAX),
        title,
        artist: String::new(),
        album: String::new(),
        album_artist: String::new(),
        genre: String::new(),
        composer: String::new(),
        comment: String::new(),
        year: 0,
        track_number: 0,
        track_count: 0,
        disc_number: 0,
        disc_count: 0,
        compilation: false,
    };
    let mut cover = None;
    if let Some(metadata) = reader.metadata().skip_to_latest() {
        apply_tags(&mut upload, metadata);
        cover = front_cover(metadata);
    }
    Ok(SongFile { upload, cover })
}

/// Bytes of audio and their length in ticks. Reads the whole file, so a damaged one fails
/// here and not at Apple.
fn measure(reader: &mut dyn FormatReader, track_id: u32) -> Result<(u64, u64), SongFileError> {
    let (mut bytes, mut ticks) = (0u64, 0u64);
    loop {
        match reader.next_packet() {
            Ok(Some(packet)) if packet.track_id == track_id => {
                bytes += packet.data.len() as u64;
                ticks += packet.dur.get();
            }
            Ok(Some(_)) => {}
            Ok(None) => return Ok((bytes, ticks)),
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                return Ok((bytes, ticks));
            }
            Err(err) => return Err(SongFileError::Unreadable(err.to_string())),
        }
    }
}

fn apply_tags(song: &mut SongUpload, metadata: &MetadataRevision) {
    let per_track = metadata.per_track.iter().map(|track| &track.metadata);
    let tags = std::iter::once(&metadata.media)
        .chain(per_track)
        .flat_map(|container| &container.tags)
        .filter_map(|tag| tag.std.as_ref());
    let number = |value: &u64| u16::try_from(*value).unwrap_or(0);
    for tag in tags {
        match tag {
            StandardTag::TrackTitle(value) if !value.trim().is_empty() => {
                song.title = value.to_string();
            }
            StandardTag::Artist(value) => song.artist = value.to_string(),
            StandardTag::Album(value) => song.album = value.to_string(),
            StandardTag::AlbumArtist(value) => song.album_artist = value.to_string(),
            StandardTag::Genre(value) => song.genre = value.to_string(),
            StandardTag::Composer(value) => song.composer = value.to_string(),
            StandardTag::Comment(value) => song.comment = value.to_string(),
            StandardTag::TrackNumber(value) => song.track_number = number(value),
            StandardTag::TrackTotal(value) => song.track_count = number(value),
            StandardTag::DiscNumber(value) => song.disc_number = number(value),
            StandardTag::DiscTotal(value) => song.disc_count = number(value),
            StandardTag::CompilationFlag(value) => song.compilation = *value,
            StandardTag::RecordingYear(year) | StandardTag::ReleaseYear(year) => song.year = *year,
            StandardTag::RecordingDate(date) | StandardTag::ReleaseDate(date) => {
                if let Some(Ok(year)) = date.get(..4).map(str::parse) {
                    song.year = year;
                }
            }
            _ => {}
        }
    }
}

fn front_cover(metadata: &MetadataRevision) -> Option<Vec<u8>> {
    let per_track = metadata
        .per_track
        .iter()
        .flat_map(|track| &track.metadata.visuals);
    let visuals: Vec<&Visual> = metadata.media.visuals.iter().chain(per_track).collect();
    visuals
        .iter()
        .find(|visual| visual.usage == Some(StandardVisualKey::FrontCover))
        .or(visuals.first())
        .map(|visual| visual.data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Silent 128 kbps, 44.1 kHz stereo MP3 frames after an ID3v2.3 tag.
    fn mp3(tags: &[(&[u8; 4], &str)], frames: usize) -> Vec<u8> {
        let mut body = Vec::new();
        for (id, value) in tags {
            body.extend_from_slice(*id);
            body.extend_from_slice(&(value.len() as u32 + 1).to_be_bytes());
            body.extend_from_slice(&[0, 0, 0]);
            body.extend_from_slice(value.as_bytes());
        }
        let size = body.len() as u32;
        let mut file = b"ID3\x03\x00\x00".to_vec();
        file.extend([21, 14, 7, 0].map(|shift| (size >> shift & 0x7f) as u8));
        file.extend(body);
        for _ in 0..frames {
            file.extend_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
            file.extend(std::iter::repeat_n(0, 413));
        }
        file
    }

    #[test]
    fn reads_the_tags_and_length_of_an_mp3() {
        let file = mp3(
            &[
                (b"TIT2", "Title"),
                (b"TPE1", "Artist"),
                (b"TALB", "Album"),
                (b"TRCK", "3/12"),
                (b"TYER", "1999"),
            ],
            100,
        );
        let song = parse("file.mp3", file).unwrap().upload;
        assert_eq!(song.format, SongUploadFormat::Mp3);
        assert_eq!(
            (&*song.title, &*song.artist, &*song.album),
            ("Title", "Artist", "Album")
        );
        assert_eq!(
            (song.track_number, song.track_count, song.year),
            (3, 12, 1999)
        );
        assert_eq!((song.sample_rate, song.bit_rate_kbps), (44_100, 128));
        assert!((2_500..=2_700).contains(&song.duration_ms));
    }

    #[test]
    fn names_an_untagged_song_after_its_file() {
        let song = parse("Some Song.mp3", mp3(&[], 50)).unwrap().upload;
        assert_eq!(song.title, "Some Song");
    }

    #[test]
    fn refuses_formats_that_apple_would_want_converted() {
        let mut wav = b"RIFF\x2c\x01\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x02\x00".to_vec();
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&176_400u32.to_le_bytes());
        wav.extend_from_slice(&[4, 0, 16, 0]);
        wav.extend_from_slice(b"data\x08\x01\x00\x00");
        wav.extend_from_slice(&[0; 264]);
        for file in [wav, b"fLaC".to_vec(), b"not audio".to_vec()] {
            assert!(matches!(
                parse("song.mp3", file),
                Err(SongFileError::Unsupported)
            ));
        }
    }

    #[test]
    fn auto_converts_wav_to_m4a_when_transcoder_available() {
        let has_transcoder =
            cfg!(target_os = "macos") || crate::cast::tv_ffmpeg::find_ffmpeg().is_some();
        if !has_transcoder {
            return;
        }
        // 0.5 second silent 44.1 kHz 16-bit stereo WAV
        let data_len: u32 = 44_100 * 2 * 2 / 2;
        let mut wav = Vec::with_capacity(44 + data_len as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&176_400u32.to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.resize(44 + data_len as usize, 0);

        let wav_path =
            std::env::temp_dir().join(format!("amuseic-test-upload-{}.wav", std::process::id()));
        let _guard = TempFileGuard(wav_path.clone());
        std::fs::write(&wav_path, wav).unwrap();

        let song = read_song_file(&wav_path).unwrap().upload;
        assert_eq!(song.format, SongUploadFormat::M4a);
        assert!(song.file_name.ends_with(".m4a"));
        assert!((400..=700).contains(&song.duration_ms));
    }

    #[test]
    fn finds_the_songs_of_a_folder_and_its_subfolders_in_order() {
        let root = std::env::temp_dir().join(format!("amuseic-test-{}-folder", std::process::id()));
        std::fs::create_dir_all(root.join("Disc 2")).unwrap();
        std::fs::create_dir_all(root.join("Disc 1")).unwrap();
        for file in [
            "Disc 2/01.flac",
            "Disc 1/02.mp3",
            "Disc 1/01.M4A",
            "Disc 1/._01.M4A",
            "Disc 1/cover.jpg",
            "notes.txt",
        ] {
            std::fs::write(root.join(file), b"").unwrap();
        }

        let found = find_song_files(&root);
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(
            found.songs,
            ["Disc 1/01.M4A", "Disc 1/02.mp3", "Disc 2/01.flac"].map(|file| root.join(file))
        );
        assert!(found.unreadable.is_empty());
    }

    #[test]
    fn reports_a_folder_that_cannot_be_read() {
        let missing = std::env::temp_dir().join("amuseic-test-no-such-folder");
        let found = find_song_files(&missing);
        assert!(found.songs.is_empty());
        assert_eq!(found.unreadable[0].0, missing);
    }

    fn temp_file(name: &str) -> TempFileGuard {
        let name = format!("amuseic-test-{}-{name}", std::process::id());
        TempFileGuard(std::env::temp_dir().join(name))
    }

    /// Runs FFmpeg to make a test file. False when FFmpeg is not installed.
    fn ffmpeg(args: &[&str], output: &Path) -> bool {
        let Some(ffmpeg) = crate::cast::tv_ffmpeg::find_ffmpeg() else {
            return false;
        };
        let status = std::process::Command::new(ffmpeg)
            .args(["-v", "error", "-y"])
            .args(args)
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success());
        true
    }

    const VIDEO: [&str; 12] = [
        "-f",
        "lavfi",
        "-i",
        "testsrc=d=1:s=64x64",
        "-f",
        "lavfi",
        "-i",
        "sine=d=1",
        "-c:v",
        "mpeg4",
        "-c:a",
        "aac",
    ];

    #[test]
    fn keeps_the_tags_of_a_lossless_file_over_the_upload_limit() {
        if !cfg!(target_os = "macos") && crate::cast::tv_ffmpeg::find_ffmpeg().is_none() {
            return;
        }
        let id3 = mp3(
            &[(b"TIT2", "Title"), (b"TPE1", "Artist"), (b"TALB", "Album")],
            0,
        );
        // Silent 192 kHz, 32-bit stereo.
        let audio_len = MAX_BYTES as u32;
        let mut aiff = b"FORM".to_vec();
        aiff.extend_from_slice(&(54 + audio_len + id3.len() as u32).to_be_bytes());
        aiff.extend_from_slice(b"AIFFCOMM\x00\x00\x00\x12\x00\x02");
        aiff.extend_from_slice(&(audio_len / 8).to_be_bytes());
        aiff.extend_from_slice(b"\x00\x20\x40\x10\xbb\x80\x00\x00\x00\x00\x00\x00");
        aiff.extend_from_slice(b"SSND");
        aiff.extend_from_slice(&(8 + audio_len).to_be_bytes());
        aiff.extend_from_slice(&[0; 8]);
        let path = temp_file("large.aiff");
        std::fs::write(&path.0, &aiff).unwrap();
        let mut file = std::fs::File::options().append(true).open(&path.0).unwrap();
        file.set_len(aiff.len() as u64 + u64::from(audio_len))
            .unwrap();
        let mut tail = b"ID3 ".to_vec();
        tail.extend_from_slice(&(id3.len() as u32).to_be_bytes());
        tail.extend(id3);
        file.write_all(&tail).unwrap();

        let song = read_song_file(&path.0).unwrap().upload;
        assert_eq!(
            (&*song.title, &*song.artist, &*song.album),
            ("Title", "Artist", "Album")
        );
    }

    #[test]
    fn refuses_a_video_over_the_upload_limit() {
        let path = temp_file("large.mp4");
        if !ffmpeg(&VIDEO, &path.0) {
            return;
        }
        let mut file = std::fs::File::options().append(true).open(&path.0).unwrap();
        let padding = MAX_BYTES as u32;
        file.write_all(&padding.to_be_bytes()).unwrap();
        file.write_all(b"free").unwrap();
        let len = file.metadata().unwrap().len();
        file.set_len(len + u64::from(padding) - 8).unwrap();

        assert!(matches!(
            read_song_file(&path.0),
            Err(SongFileError::Unsupported)
        ));
    }

    #[test]
    fn refuses_a_video_that_only_ffmpeg_can_read() {
        let path = temp_file("video.avi");
        if !ffmpeg(&VIDEO, &path.0) {
            return;
        }
        assert!(matches!(
            read_song_file(&path.0),
            Err(SongFileError::Unsupported)
        ));
    }

    #[test]
    fn does_not_take_an_embedded_cover_for_a_video() {
        let path = temp_file("cover.flac");
        let song = [
            "-f",
            "lavfi",
            "-i",
            "sine=d=1",
            "-f",
            "lavfi",
            "-i",
            "color=red:s=64x64",
            "-map",
            "0",
            "-map",
            "1",
            "-frames:v",
            "1",
            "-c:v",
            "mjpeg",
            "-disposition:v",
            "attached_pic",
        ];
        if !ffmpeg(&song, &path.0) {
            return;
        }
        assert!(read_song_file(&path.0).unwrap().cover.is_some());
    }
}
