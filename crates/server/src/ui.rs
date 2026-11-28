//! The UI, embedded in the binary at compile time (`ui/dist` if built, else a fallback page).

use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "$UI_DIST_DIR"]
struct Assets;

/// One embedded file.
#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// Look up an embedded file by path relative to the UI root, for example `index.html`.
pub fn asset(path: &str) -> Option<Asset> {
    Assets::get(path).map(|file| Asset {
        mime: file.metadata.mimetype().to_owned(),
        bytes: file.data.into_owned(),
    })
}

/// Paths of every embedded file.
pub fn asset_paths() -> Vec<String> {
    Assets::iter().map(|p| p.into_owned()).collect()
}
