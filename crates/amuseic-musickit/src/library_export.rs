use amuseic_apple_auth::{DaapLibraryExport, DaapSongTags, DaapTrack};
use rusqlite::{Connection, OpenFlags, Row};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Apple's `aeCM` value for a song that comes with the subscription.
const CLOUD_MATCH_SUBSCRIPTION: u32 = 8;

/// Apple sends catalog artist and album ids for subscription songs, but only a song id for an
/// upload it matched. Songs with those ids that are unavailable were not subscription songs.
const SONGS_SQL: &str = "
    SELECT s.sync_id, e.title, COALESCE(e.artist_name, ia.item_artist, '') AS artist,
           COALESCE(e.collection_description, '') AS album, COALESCE(c.composer, '') AS composer,
           COALESCE(g.genre, '') AS genre, e.total_time_ms, i.track_number, i.disc_number,
           i.date_added, i.is_compilation, e.content_rating, COALESCE(st.liked_state, 0) AS liked,
           s.is_subscription AND s.cloud_asset_available
               AND (s.store_artist_id > 0 OR s.store_album_id > 0) AS is_apple_music,
           t.tags_json
    FROM item i
    JOIN item_extra e USING (item_pid)
    JOIN item_store s USING (item_pid)
    LEFT JOIN item_stats st USING (item_pid)
    LEFT JOIN item_artist ia USING (item_artist_pid)
    LEFT JOIN composer c USING (composer_pid)
    LEFT JOIN genre g USING (genre_id)
    LEFT JOIN amuseic_song_tags t ON t.daap_id = s.sync_id
    WHERE i.media_type = 8 AND i.in_my_library = 1
    ORDER BY s.sync_id, i.item_pid";

#[derive(Debug, thiserror::Error)]
pub enum LibraryExportError {
    #[error("no synced library at {}; open AMuseic and sync your library first", .0.display())]
    Missing(PathBuf),
    #[error("the synced library has no songs")]
    Empty,
    #[error("could not read the synced library: {0}")]
    Read(#[from] rusqlite::Error),
    #[error("could not write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct ExportedSongs {
    pub written: usize,
    /// Songs with no title or no cloud id yet, which Apple Music leaves out as well.
    pub left_out: usize,
}

/// Writes the songs of the library database at `db_path` to `target`, laid out like Apple
/// Music's `Library.xml`. Only reads the database, so AMuseic can be running.
pub fn export_synced_library(
    db_path: &Path,
    target: &Path,
    now_unix: i64,
) -> Result<ExportedSongs, LibraryExportError> {
    if !db_path.is_file() {
        return Err(LibraryExportError::Missing(db_path.to_owned()));
    }
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    let songs = read_songs(&conn)?;
    let total = songs.len();
    let tracks: Vec<DaapTrack> = songs
        .into_iter()
        .filter(|song| song.daap_id > 0 && !song.title.is_empty())
        .collect();
    if tracks.is_empty() {
        return Err(LibraryExportError::Empty);
    }
    let exported = ExportedSongs {
        written: tracks.len(),
        left_out: total - tracks.len(),
    };
    let export = DaapLibraryExport {
        tracks,
        playlists: Vec::new(),
    };
    let xml = export.to_xml(env!("CARGO_PKG_VERSION"), now_unix);
    replace_file(target, xml.as_bytes()).map_err(|source| LibraryExportError::Write {
        path: target.to_owned(),
        source,
    })?;
    Ok(exported)
}

fn read_songs(conn: &Connection) -> rusqlite::Result<Vec<DaapTrack>> {
    conn.prepare(SONGS_SQL)?.query_map([], read_song)?.collect()
}

fn read_song(row: &Row<'_>) -> rusqlite::Result<DaapTrack> {
    let text = |column: &str| Ok::<_, rusqlite::Error>(trimmed(&row.get::<_, String>(column)?));
    let tags: Option<DaapSongTags> = row
        .get::<_, Option<String>>("tags_json")?
        .map(|json| serde_json::from_str(&json))
        .transpose()
        .map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                row.as_ref().column_index("tags_json").unwrap_or_default(),
                rusqlite::types::Type::Text,
                Box::new(err),
            )
        })?;
    let (album_artist, composer, genre) = match &tags {
        Some(tags) => (
            trimmed(&tags.album_artist),
            trimmed(&tags.composer),
            trimmed(&tags.genre),
        ),
        None => (String::new(), text("composer")?, text("genre")?),
    };
    Ok(DaapTrack {
        daap_id: row.get("sync_id")?,
        title: text("title")?,
        artist_name: text("artist")?,
        album_name: text("album")?,
        album_artist,
        composer,
        genre,
        duration_ms: row.get::<_, f64>("total_time_ms")? as u64,
        track_number: row.get("track_number")?,
        disc_number: row.get("disc_number")?,
        date_added_unix: row.get("date_added")?,
        is_compilation: row.get("is_compilation")?,
        is_explicit: row.get::<_, i64>("content_rating")? == 1,
        liked_state: row.get("liked")?,
        cloud_match: if row.get("is_apple_music")? {
            CLOUD_MATCH_SUBSCRIPTION
        } else {
            0
        },
        tags,
        ..Default::default()
    })
}

/// Apple Music exports names without the spaces around them.
fn trimmed(name: &str) -> String {
    name.trim().to_owned()
}

/// Leaves the old file in place unless all of the new one was written.
fn replace_file(target: &Path, contents: &[u8]) -> std::io::Result<()> {
    let name = target.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{}.tmp", std::process::id()));
    let temp = target.with_file_name(temp_name);
    let written = File::create(&temp)
        .and_then(|mut file| {
            file.write_all(contents)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, target));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library_db::LibraryDb;
    use amuseic_core::models::TrackItem;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "amuseic-library-export-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn export(&self) -> Result<ExportedSongs, LibraryExportError> {
            export_synced_library(&self.0.join("library.db"), &self.0.join("out.xml"), 1)
        }

        fn xml(&self) -> String {
            std::fs::read_to_string(self.0.join("out.xml")).unwrap()
        }

        fn files(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| !name.starts_with("library.db"))
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn song(id: &str, title: &str) -> TrackItem {
        TrackItem {
            id: id.into(),
            title: title.into(),
            in_library: true,
            ..Default::default()
        }
    }

    /// Numbers the songs from 1 and returns the still open database.
    fn save(dir: &TestDir, songs: &[TrackItem]) -> LibraryDb {
        let db = LibraryDb::open(Some(&dir.0)).unwrap();
        let ids = (1..).zip(songs.iter().map(|s| s.id.clone())).collect();
        db.save_songs(&songs.iter().cloned().collect(), &ids)
            .unwrap();
        db
    }

    fn track(xml: &str, id: u32) -> &str {
        let start = xml.find(&format!("\t\t<key>{id}</key>\n")).unwrap();
        let end = xml[start..].find("\t\t</dict>\n").unwrap();
        &xml[start..start + end]
    }

    #[test]
    fn writes_the_known_tags_of_a_song_and_leaves_out_the_rest() {
        let dir = TestDir::new("tags");
        let saved = TrackItem {
            artist_name: "Bain & <Wolfkind>".into(),
            album_name: "Album ".into(),
            duration_ms: 182_200,
            track_number: 3,
            date_added_unix: 1_724_587_339,
            is_favorited: true,
            ..song("i.1", "Laugh\u{1}able ")
        };
        let db = save(&dir, &[saved]);
        let tags = serde_json::json!({
            "title": "Laughable", "artist": "Bain & <Wolfkind>", "album": "Album",
            "album_artist": "Various", "genre": " ", "composer": "", "year": 1995,
            "track_number": 3, "disc_number": 0, "compilation": false,
        });
        db.save_song_tags(&[(1, tags.to_string())], &[], false)
            .unwrap();

        assert_eq!(
            dir.export().unwrap(),
            ExportedSongs {
                written: 1,
                left_out: 0
            }
        );
        let expected = "\t\t<key>1</key>
\t\t<dict>
\t\t\t<key>Track ID</key><integer>1</integer>
\t\t\t<key>Name</key><string>Laughable</string>
\t\t\t<key>Artist</key><string>Bain &#38; &#60;Wolfkind&#62;</string>
\t\t\t<key>Album Artist</key><string>Various</string>
\t\t\t<key>Album</key><string>Album</string>
\t\t\t<key>Total Time</key><integer>182200</integer>
\t\t\t<key>Track Number</key><integer>3</integer>
\t\t\t<key>Year</key><integer>1995</integer>
\t\t\t<key>Date Added</key><date>2024-08-25T12:02:19Z</date>
\t\t\t<key>Loved</key><true/>
\t\t\t<key>Favorited</key><true/>
\t\t\t<key>Persistent ID</key><string>0000000000000001</string>
\t\t\t<key>Track Type</key><string>Remote</string>
";
        assert_eq!(track(&dir.xml(), 1), expected);
        assert_eq!(dir.files(), ["out.xml"]);
    }

    #[test]
    fn only_subscription_songs_are_apple_music() {
        let dir = TestDir::new("streaming");
        let with_ids = |id: &str, artist: &str, album: &str| TrackItem {
            catalog_id: "500".into(),
            artist_catalog_id: artist.into(),
            album_catalog_id: album.into(),
            ..song(id, id)
        };
        let _db = save(
            &dir,
            &[
                with_ids("streaming", "10", "20"),
                with_ids("artist edited", "", "20"),
                with_ids("matched", "", ""),
                TrackItem {
                    is_unavailable: true,
                    ..with_ids("no longer sold", "10", "20")
                },
                song("uploaded", "uploaded"),
            ],
        );
        dir.export().unwrap();
        let xml = dir.xml();
        let streaming =
            [1, 2, 3, 4, 5].map(|id| track(&xml, id).contains("<key>Apple Music</key><true/>"));
        assert_eq!(streaming, [true, true, false, false, false]);
    }

    #[test]
    fn leaves_out_untitled_and_playlist_only_songs() {
        let dir = TestDir::new("filter");
        let playlist_only = TrackItem {
            in_library: false,
            ..song("i.3", "Playlist only")
        };
        let _db = save(&dir, &[song("i.1", "Kept"), song("i.2", ""), playlist_only]);
        assert_eq!(
            dir.export().unwrap(),
            ExportedSongs {
                written: 1,
                left_out: 1
            }
        );
        assert!(!dir.xml().contains("Playlist only"));
    }

    #[test]
    fn a_failed_export_keeps_the_old_file() {
        let dir = TestDir::new("failure");
        std::fs::write(dir.0.join("out.xml"), "old").unwrap();
        assert!(matches!(dir.export(), Err(LibraryExportError::Missing(_))));
        let _db = save(&dir, &[]);
        assert!(matches!(dir.export(), Err(LibraryExportError::Empty)));
        assert_eq!(dir.xml(), "old");

        std::fs::create_dir(dir.0.join("folder")).unwrap();
        assert!(replace_file(&dir.0.join("folder"), b"new").is_err());
        assert_eq!(dir.files(), ["folder", "out.xml"]);
    }
}
