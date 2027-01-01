//! Raster image loading kept separate from UI drawing.
//!
//! Decoding currently runs synchronously at startup. `load_raster` owns the
//! whole decode step and returns plain owned pixel data with no UI types, so it
//! can later be moved to a background worker thread without changing the UI
//! layer's contract.

use std::path::{Path, PathBuf};

use image::ImageReader;

/// A decoded raster image in unmultiplied RGBA8, row-major from top to bottom.
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Human-readable failures that can be shown directly in the UI.
#[derive(Debug)]
pub enum LoadError {
    NotFound(PathBuf),
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Decode {
        path: PathBuf,
        source: image::ImageError,
    },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "Image file not found: {}", path.display()),
            Self::Io { path, source } => {
                write!(f, "Unable to read image '{}': {source}", path.display())
            }
            Self::Decode { path, source } => {
                write!(f, "Unable to decode image '{}': {source}", path.display())
            }
        }
    }
}

impl std::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotFound(_) => None,
            Self::Io { source, .. } => Some(source),
            Self::Decode { source, .. } => Some(source),
        }
    }
}

/// Open, sniff, and decode a Tier 1 raster image (PNG/JPEG/WebP).
pub fn load_raster(path: &Path) -> Result<DecodedImage, LoadError> {
    let path_buf = path.to_path_buf();

    let reader = match ImageReader::open(path) {
        Ok(reader) => reader,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            return Err(LoadError::NotFound(path_buf));
        }
        Err(source) => {
            return Err(LoadError::Io {
                path: path_buf,
                source,
            });
        }
    };

    let reader = reader
        .with_guessed_format()
        .map_err(|source| LoadError::Io {
            path: path_buf.clone(),
            source,
        })?;

    let dynamic = reader.decode().map_err(|source| LoadError::Decode {
        path: path_buf,
        source,
    })?;

    let rgba_image = dynamic.to_rgba8();
    let (width, height) = rgba_image.dimensions();
    Ok(DecodedImage {
        width,
        height,
        rgba: rgba_image.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_reports_not_found() {
        let path = std::env::temp_dir().join("peji-definitely-missing-image.png");
        let error = load_raster(&path).err().expect("missing file should fail");
        assert!(matches!(error, LoadError::NotFound(_)));
        let message = error.to_string();
        assert!(
            message.contains("not found"),
            "unexpected message: {message}"
        );
    }
}
