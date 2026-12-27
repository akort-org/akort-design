//! Premultiplied sRGB RGBA8 inline image stored inside a display list.

use std::sync::Arc;

use crate::error::{DesignError, DesignResult};

/// Premultiplied sRGB RGBA8 pixels, row-major without padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
}

impl InlineImage {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> DesignResult<Self> {
        let expected = (u64::from(width) * u64::from(height))
            .checked_mul(4)
            .and_then(|bytes| usize::try_from(bytes).ok());
        if width == 0 || height == 0 || expected != Some(rgba.len()) {
            return Err(DesignError::Validation(format!(
                "inline image of {width}x{height} px cannot hold {} RGBA bytes",
                rgba.len()
            )));
        }
        Ok(Self {
            width,
            height,
            rgba: rgba.into(),
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}
