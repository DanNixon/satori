use m3u8_rs::MediaPlaylist;
use miette::{Context, IntoDiagnostic};
use std::{fs, path::Path};

pub(super) async fn load_playlist(playlist_filename: &Path) -> miette::Result<MediaPlaylist> {
    let content = tokio::fs::read(playlist_filename)
        .await
        .into_diagnostic()
        .wrap_err("Failed to read HLS playlist file")?;

    satori_common::parse_m3u8_media_playlist(&content)
}

/// Loads the playlist, treating a missing playlist as an empty one.
///
/// The playlist does not exist until the first segment is written, and an
/// empty playlist is more useful to clients than an error.
pub(super) async fn load_playlist_or_empty(
    playlist_filename: &Path,
) -> miette::Result<MediaPlaylist> {
    match tokio::fs::metadata(playlist_filename).await {
        Ok(_) => load_playlist(playlist_filename).await,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(MediaPlaylist::default()),
        Err(error) => Err(miette::miette!("Failed to stat HLS playlist file: {error}")),
    }
}

pub(crate) fn get_size<P>(path: P) -> std::io::Result<u64>
where
    P: AsRef<Path>,
{
    let mut result: u64 = 0;

    for entry in fs::read_dir(&path)? {
        let path = entry?.path();

        if path.is_file() {
            result += path.metadata()?.len();
        } else {
            result += get_size(path)?;
        }
    }

    Ok(result)
}
