use anyhow::{anyhow, Context, Result};
use eframe::egui;
use image::imageops::FilterType;
use image::ImageFormat;
use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use sxc_core::account::MAX_AVATAR_BYTES;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};

pub fn pick_image_file_dialog() -> Option<PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    let filter: Vec<u16> = "Imagens (*.png;*.jpg;*.jpeg;*.webp)\0*.png;*.jpg;*.jpeg;*.webp\0Todos (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "Escolher foto de perfil\0".encode_utf16().collect();

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
    if !ok {
        return None;
    }
    let end = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    let path_str = String::from_utf16_lossy(&file_buf[..end]);
    if path_str.is_empty() {
        None
    } else {
        Some(PathBuf::from(path_str))
    }
}

pub fn load_and_encode_avatar_png(path: &Path) -> Result<Vec<u8>> {
    let img = image::open(path).context("Falha ao abrir imagem selecionada")?;
    encode_avatar_image_png(&img)
}

pub fn encode_avatar_image_png(img: &image::DynamicImage) -> Result<Vec<u8>> {
    let w = img.width().max(1);
    let h = img.height().max(1);
    let side = w.min(h);
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    let cropped = img.crop_imm(x, y, side, side);
    let resized = cropped.resize_exact(64, 64, FilterType::Triangle);

    let mut out = Cursor::new(Vec::new());
    resized
        .write_to(&mut out, ImageFormat::Png)
        .context("Falha ao codificar avatar PNG")?;
    let bytes = out.into_inner();
    if bytes.len() > MAX_AVATAR_BYTES {
        return Err(anyhow!(
            "Avatar PNG excedeu o limite máximo de {} KB",
            MAX_AVATAR_BYTES / 1024
        ));
    }
    Ok(bytes)
}

pub fn decode_circular_avatar_image(png_bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(png_bytes).ok()?;
    let rgba_img = img.resize_exact(64, 64, FilterType::Triangle).to_rgba8();
    let mut pixels = rgba_img.into_raw();

    let size = 64usize;
    let center = (size as f32 - 1.0) * 0.5;
    let radius = size as f32 * 0.5 - 0.8;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let mask = ((radius - dist) * 1.4 + 0.5).clamp(0.0, 1.0);
            let idx = (y * size + x) * 4;
            pixels[idx + 3] = ((pixels[idx + 3] as f32) * mask).round() as u8;
        }
    }

    Some(egui::ColorImage::from_rgba_unmultiplied([size, size], &pixels))
}

#[derive(Default)]
pub struct AvatarTextureCache {
    entries: HashMap<[u8; 32], egui::TextureHandle>,
}

impl AvatarTextureCache {
    pub fn get_or_load(
        &mut self,
        ctx: &egui::Context,
        png_bytes: &[u8],
    ) -> Option<&egui::TextureHandle> {
        let hash = *blake3::hash(png_bytes).as_bytes();
        if let std::collections::hash_map::Entry::Vacant(e) = self.entries.entry(hash) {
            let image = decode_circular_avatar_image(png_bytes)?;
            let id = format!(
                "avatar_{:02x}{:02x}{:02x}{:02x}",
                hash[0], hash[1], hash[2], hash[3]
            );
            let handle = ctx.load_texture(id, image, egui::TextureOptions::LINEAR);
            e.insert(handle);
        }
        self.entries.get(&hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgba, RgbaImage};

    #[test]
    fn avatar_encode_and_circular_decode_roundtrip() {
        let mut raw = RgbaImage::new(96, 64);
        for px in raw.pixels_mut() {
            *px = Rgba([220, 220, 220, 255]);
        }
        let png = encode_avatar_image_png(&DynamicImage::ImageRgba8(raw)).unwrap();
        assert!(!png.is_empty() && png.len() <= MAX_AVATAR_BYTES);

        let decoded = decode_circular_avatar_image(&png).expect("circular decode should succeed");
        assert_eq!(decoded.size, [64, 64]);
        // Corner pixel (0,0) must be transparent due to circular mask; center (32,32) opaque
        assert_eq!(decoded.pixels[0].a(), 0);
        assert!(decoded.pixels[32 * 64 + 32].a() > 240);
    }
}
