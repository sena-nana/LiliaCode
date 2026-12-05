use std::path::PathBuf;

use crate::{PlatformError, PlatformResult};

/// Decoded clipboard bitmap in straight RGBA8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl ClipboardImage {
    /// Encodes this RGBA8 bitmap as a standard 8-bit RGBA PNG byte vector.
    pub fn to_png_bytes(&self) -> PlatformResult<Vec<u8>> {
        encode_rgba_png(self.width, self.height, &self.rgba)
    }
}

/// Encodes an RGBA8 pixel buffer into a standard 8-bit RGBA PNG using the workspace `png` crate.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> PlatformResult<Vec<u8>> {
    if width == 0 || height == 0 {
        return Err(PlatformError::rejected(
            "png_invalid_dimensions",
            "PNG dimensions must be non-zero",
        ));
    }
    let row_bytes = (width as usize).checked_mul(4).ok_or_else(|| {
        PlatformError::rejected("png_dimension_overflow", "PNG width overflow")
    })?;
    let expected = row_bytes.checked_mul(height as usize).ok_or_else(|| {
        PlatformError::rejected("png_dimension_overflow", "PNG size overflow")
    })?;
    if rgba.len() != expected {
        return Err(PlatformError::rejected(
            "png_buffer_mismatch",
            format!(
                "RGBA buffer length mismatch: expected {expected} bytes, got {}",
                rgba.len()
            ),
        ));
    }

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|err| PlatformError::transient("png_encode_header_failed", err))?;
        writer
            .write_image_data(rgba)
            .map_err(|err| PlatformError::transient("png_encode_data_failed", err))?;
    }
    Ok(out)
}

/// `Ok(None)` means the clipboard holds no value of the requested kind, which
/// is a normal outcome rather than a failure.
pub fn read_text() -> PlatformResult<Option<String>> {
    match open()?.get_text() {
        Ok(value) => Ok(Some(value)),
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(error) => Err(PlatformError::transient("clipboard_read_failed", error)),
    }
}

pub fn read_image() -> PlatformResult<Option<ClipboardImage>> {
    match open()?.get_image() {
        Ok(image) => {
            let width = u32::try_from(image.width).map_err(|_| invalid_image("width"))?;
            let height = u32::try_from(image.height).map_err(|_| invalid_image("height"))?;
            Ok(Some(ClipboardImage {
                width,
                height,
                rgba: image.bytes.into_owned(),
            }))
        }
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(error) => Err(PlatformError::transient("clipboard_read_failed", error)),
    }
}

pub fn read_file_paths() -> PlatformResult<Vec<PathBuf>> {
    match open()?.get().file_list() {
        Ok(paths) => Ok(paths),
        Err(arboard::Error::ContentNotAvailable) => Ok(Vec::new()),
        Err(error) => Err(PlatformError::transient("clipboard_read_failed", error)),
    }
}

pub fn write_text(value: impl Into<String>) -> PlatformResult<()> {
    open()?
        .set_text(value.into())
        .map_err(|error| PlatformError::transient("clipboard_write_failed", error))
}

fn open() -> PlatformResult<arboard::Clipboard> {
    arboard::Clipboard::new()
        .map_err(|error| PlatformError::transient("clipboard_open_failed", error))
}

fn invalid_image(dimension: &str) -> PlatformError {
    PlatformError::rejected(
        "clipboard_image_invalid",
        format!("clipboard image {dimension} is unsupported"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_rgba_png_produces_valid_decodable_png() {
        let rgba = vec![
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 255, 255, // white
        ];
        let encoded = encode_rgba_png(2, 2, &rgba).expect("encode 2x2 png");
        assert!(encoded.starts_with(b"\x89PNG\r\n\x1a\n"));

        let decoder = png::Decoder::new(std::io::Cursor::new(&encoded));
        let mut reader = decoder.read_info().expect("read png header");
        let mut decoded = vec![0; reader.output_buffer_size().expect("buffer size")];
        let info = reader.next_frame(&mut decoded).expect("decode png frame");
        assert_eq!(info.width, 2);
        assert_eq!(info.height, 2);
        assert_eq!(&decoded[..info.buffer_size()], rgba.as_slice());
    }

    #[test]
    fn encode_rgba_png_rejects_mismatched_buffer() {
        let err = encode_rgba_png(2, 2, &[0u8; 4]).expect_err("must reject short buffer");
        assert!(err.to_string().contains("mismatch"));
    }
}
