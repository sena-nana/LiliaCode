//! Pictures decoded for the user and the textures that show them.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use nana_ui::{GpuContext, HostTextureRegistry, HostTextureRgba8Format, TextureSlot};

/// Decoded pixels.
#[derive(Clone)]
pub struct Image {
    pub size: [u32; 2],
    pub rgba: Arc<[u8]>,
}

impl Image {
    /// Neither side is longer than `max_side`.
    pub fn decode(bytes: &[u8], max_side: Option<u32>) -> Result<Self, String> {
        let decoded = image::load_from_memory(bytes).map_err(|err| err.to_string())?;
        let decoded = match max_side {
            Some(max) if decoded.width().max(decoded.height()) > max => decoded.thumbnail(max, max),
            _ => decoded,
        };
        let rgba = decoded.into_rgba8();
        Ok(Self {
            size: rgba.dimensions().into(),
            rgba: rgba.into_raw().into(),
        })
    }
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Image({}x{})", self.size[0], self.size[1])
    }
}

impl PartialEq for Image {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.rgba, &other.rgba)
    }
}

impl Eq for Image {}

/// A picture that a window shows. Its texture goes with the last clone.
#[derive(Clone, Debug)]
pub struct Picture(Arc<Texture>);

#[derive(Debug)]
struct Texture {
    slot: TextureSlot,
    size: [u32; 2],
}

impl Drop for Texture {
    fn drop(&mut self) {
        self.slot.remove();
    }
}

impl Picture {
    /// For the window that `textures` belongs to.
    pub fn new(textures: &HostTextureRegistry, size: [u32; 2]) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("lilia.picture.{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let slot = textures.slot(name);
        Self(Arc::new(Texture { slot, size }))
    }

    pub fn draw(&self, gpu: &GpuContext, image: &Image) {
        let [width, height] = image.size;
        let format = HostTextureRgba8Format::SrgbStraight;
        let _ = self
            .0
            .slot
            .upload_rgba8(gpu, width, height, format, &image.rgba);
    }

    pub fn slot(&self) -> &str {
        self.0.slot.name().as_str()
    }

    pub fn size(&self) -> [u32; 2] {
        self.0.size
    }
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Picture {}
