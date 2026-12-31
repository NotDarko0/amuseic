//! `AMuseic library`: exports the synced library from a terminal or script. It reads the library
//! database itself, so AMuseic does not have to be running.

use super::state::shared_library_store;
use amuseic_engine::integrations::unix_now_secs;
use amuseic_musickit::library_export::export_synced_library;
use std::path::Path;

const USAGE: &str = "\
usage: AMuseic library export <file.xml>

Writes the songs AMuseic last synced to an XML file laid out like Apple Music's own
library export. AMuseic does not have to be running.";

/// Runs `AMuseic library <args>` and returns the process exit code.
pub(crate) fn run(args: &[String]) -> i32 {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["--help" | "-h"] => {
            println!("{USAGE}");
            0
        }
        ["export", file] if !file.is_empty() && !file.starts_with('-') => match export(file) {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("AMuseic: {err}");
                1
            }
        },
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

fn export(file: &str) -> Result<(), String> {
    let db_path = shared_library_store()
        .db_path()
        .ok_or("no AMuseic data folder on this system")?;
    let songs = export_synced_library(&db_path, Path::new(file), unix_now_secs() as i64)
        .map_err(|err| err.to_string())?;
    println!("Exported {} songs to {file}", songs.written);
    if songs.left_out > 0 {
        eprintln!(
            "AMuseic: left out {} songs with no title or no cloud ID",
            songs.left_out
        );
    }
    Ok(())
}
