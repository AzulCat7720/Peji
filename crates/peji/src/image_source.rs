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

/// Decode a raster image and downscale it into a square-bounded thumbnail.
pub fn load_raster_thumbnail(path: &Path, max_size: u32) -> Result<DecodedImage, LoadError> {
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
    let rgba = dynamic.to_rgba8();
    let (width, height) = rgba.dimensions();
    let max_size = max_size.max(1);
    if width <= max_size && height <= max_size {
        return Ok(DecodedImage {
            width,
            height,
            rgba: rgba.into_raw(),
        });
    }
    let scale = f64::from(max_size) / f64::from(width.max(height));
    let target_width = ((f64::from(width) * scale).ceil() as u32).max(1);
    let target_height = ((f64::from(height) * scale).ceil() as u32).max(1);
    let thumbnail = image::imageops::thumbnail(&rgba, target_width, target_height);
    Ok(DecodedImage {
        width: thumbnail.width(),
        height: thumbnail.height(),
        rgba: thumbnail.into_raw(),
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
