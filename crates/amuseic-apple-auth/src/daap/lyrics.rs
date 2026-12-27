use super::dmap;
use super::mutations::open_session_and_db;
use super::tags::find_item;
use crate::client::AppleStoreError;
use crate::ffi::{aauth_client, aauth_store_session};
use std::time::Duration;

const LYRICS_TOKEN_META: &str = "dmap.itemid,com.apple.itunes.cloud-lyrics-token";

fn build_lyrics_info_payload(daap_id: u32) -> Vec<u8> {
    let mut ids = Vec::new();
    dmap::push_atom(&mut ids, b"miid", &daap_id.to_be_bytes());
    let mut request = Vec::new();
    dmap::push_atom(&mut request, b"mikd", &[2]);
    dmap::push_atom(&mut request, b"mida", &ids);
    let mut body = Vec::new();
    dmap::push_atom(&mut body, b"ajLi", &request);
    body
}

/// The token of the lyrics saved with a library item, or `None` when there are none.
pub(super) fn lyrics_token(item: &[u8]) -> Option<String> {
    dmap::iter_atoms(item)
        .find(|(tag, _)| tag == b"aeCt")
        .and_then(|(_, token)| dmap::decode_str(token))
        .filter(|token| !token.is_empty())
}

fn has_lyrics_token(body: &[u8], daap_id: u32) -> Result<bool, AppleStoreError> {
    let item = find_item(body, daap_id).ok_or_else(|| {
        AppleStoreError::Store(format!("DAAP song {daap_id} not found in cloud library"))
    })?;
    Ok(lyrics_token(item).is_some())
}

fn parse_lyrics_url(body: &[u8], daap_id: u32) -> Result<String, AppleStoreError> {
    find_item(body, daap_id)
        .and_then(|item| dmap::parse_str_recursive(item, *b"mdvl"))
        .ok_or_else(|| {
            AppleStoreError::Store(format!("Apple returned no lyrics address for {daap_id}"))
        })
}

fn download_lyrics(url: &str) -> Result<String, AppleStoreError> {
    // The address is signed, so it stays out of the error.
    let transport = |err: reqwest::Error| {
        AppleStoreError::Transport(format!("Lyrics download failed: {}", err.without_url()))
    };
    let bytes = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .and_then(|http| http.get(url).send())
        .and_then(|reply| reply.error_for_status())
        .and_then(|reply| reply.bytes())
        .map_err(transport)?;
    String::from_utf8(bytes.to_vec())
        .map_err(|_| AppleStoreError::Store("Saved lyrics are not UTF-8 text".into()))
}

/// Reads the lyrics the user saved with a library song. `None` when there are none; Apple
/// Music's own lyrics do not count.
pub(crate) fn fetch_song_lyrics(
    client: *mut aauth_client,
    session: *mut aauth_store_session,
    daap_id: u32,
) -> Result<Option<String>, AppleStoreError> {
    let (daap, db_id, _) = open_session_and_db(client, session)?;
    let (base_url, session_id) = (daap.base_url(), daap.session_id());
    // Apple keeps returning the address of deleted lyrics, but drops their token.
    let url = format!(
        "{base_url}/databases/{db_id}/items?session-id={session_id}&meta={LYRICS_TOKEN_META}&query=%27dmap.itemid:{daap_id}%27"
    );
    if !has_lyrics_token(&daap.get(&url, "DAAP lyrics token")?, daap_id)? {
        return Ok(None);
    }
    let url = format!(
        "{base_url}/databases/{db_id}/extra_data/cloud-lyrics-info?session-id={session_id}"
    );
    let info = daap.post_dmap(
        &url,
        &build_lyrics_info_payload(daap_id),
        "DAAP cloud-lyrics-info",
    )?;
    download_lyrics(&parse_lyrics_url(&info, daap_id)?).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        dmap::push_atom(&mut out, tag, payload);
        out
    }

    fn reply(container: &[u8; 4], fields: &[Vec<u8>]) -> Vec<u8> {
        let item = [atom(b"miid", &77_u32.to_be_bytes()), fields.concat()].concat();
        atom(container, &atom(b"mlcl", &atom(b"mlit", &item)))
    }

    #[test]
    fn only_a_token_means_that_a_song_has_lyrics() {
        let saved = reply(b"adbs", &[atom(b"aeCt", b"e3795cc6")]);
        assert!(has_lyrics_token(&saved, 77).unwrap());
        assert!(!has_lyrics_token(&reply(b"adbs", &[]), 77).unwrap());
        assert!(has_lyrics_token(&saved, 78).is_err());
    }

    #[test]
    fn finds_the_lyrics_address_of_the_song() {
        let address = [
            atom(b"mdky", b"text-url"),
            atom(b"mdvl", b"https://example.com/lyrics?a=1"),
        ];
        let info = reply(b"ajLr", &[atom(b"mdcl", &address.concat())]);
        assert_eq!(
            parse_lyrics_url(&info, 77).unwrap(),
            "https://example.com/lyrics?a=1"
        );
        assert!(parse_lyrics_url(&reply(b"ajLr", &[]), 77).is_err());
    }
}
