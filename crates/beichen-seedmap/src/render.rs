//! Shared RGBA map types & zero-extra-dependency PNG writer.
//!
//! Powers both the headless `beichen-seedmap render` CLI and the interactive
//! native Windows Beichen Seed Map GUI viewer.

use std::io::Write;
use std::path::Path;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use serde::{Deserialize, Serialize};

use crate::structures::StructureMask;

/// Available visualization layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MapLayer {
    /// Biomes with directional 3D terrain hill-shading & coastline crispness.
    ShadedBiomes,
    /// Pure flat Cubiomes-style biome colors.
    FlatBiomes,
    /// Terrain elevation heatmap (ocean blue -> green -> brown -> white peaks).
    Heightmap,
    /// Continentalness (oceans vs inland continents).
    Continentalness,
    /// Temperature gradient (frozen blue -> temperate green -> hot orange/red).
    Temperature,
    /// Humidity gradient (arid tan -> lush dark green).
    Humidity,
    /// Biomes overlaid with deterministic slime chunks.
    SlimeChunks,
}

impl MapLayer {
    pub const ALL: [MapLayer; 7] = [
        Self::ShadedBiomes,
        Self::FlatBiomes,
        Self::Heightmap,
        Self::Continentalness,
        Self::Temperature,
        Self::Humidity,
        Self::SlimeChunks,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::ShadedBiomes => "shaded",
            Self::FlatBiomes => "biomes",
            Self::Heightmap => "height",
            Self::Continentalness => "continentalness",
            Self::Temperature => "temperature",
            Self::Humidity => "humidity",
            Self::SlimeChunks => "slime",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ShadedBiomes => "Shaded Biomes",
            Self::FlatBiomes => "Flat Biomes",
            Self::Heightmap => "Heightmap",
            Self::Continentalness => "Continentalness",
            Self::Temperature => "Temperature",
            Self::Humidity => "Humidity",
            Self::SlimeChunks => "Slime Chunks",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "shaded" | "shaded_biomes" | "relief" => Some(Self::ShadedBiomes),
            "biomes" | "flat" | "flat_biomes" => Some(Self::FlatBiomes),
            "height" | "heightmap" | "elevation" => Some(Self::Heightmap),
            "continentalness" | "cont" | "oceans" => Some(Self::Continentalness),
            "temperature" | "temp" => Some(Self::Temperature),
            "humidity" | "humid" => Some(Self::Humidity),
            "slime" | "slime_chunks" => Some(Self::SlimeChunks),
            _ => None,
        }
    }
}

/// Parameters describing a rendered viewport.
#[derive(Clone, Debug)]
pub struct MapRenderConfig {
    pub width: usize,
    pub height: usize,
    /// World X coordinate at the center of the image.
    pub center_x: f32,
    /// World Z coordinate at the center of the image.
    pub center_z: f32,
    /// World blocks per pixel (`1.0` = 1 block/px, `4.0` = 4 blocks/px, `0.25` = zoomed in 4×).
    pub blocks_per_pixel: f32,
    pub layer: MapLayer,
    /// Optional structure marker overlay mask (for headless PNG export).
    pub draw_structures: StructureMask,
    /// Optional world-border square radius in blocks (`Some(1500)` draws `±1500` red border).
    pub border_radius: Option<i32>,
    /// Draw chunk/region grid lines.
    pub show_grid: bool,
    /// Draw origin `(0, 0)` crosshair.
    pub show_origin: bool,
}

impl Default for MapRenderConfig {
    fn default() -> Self {
        Self {
            width: 512,
            height: 512,
            center_x: 0.0,
            center_z: 0.0,
            blocks_per_pixel: 6.0,
            layer: MapLayer::ShadedBiomes,
            draw_structures: StructureMask::NONE,
            border_radius: None,
            show_grid: false,
            show_origin: true,
        }
    }
}

/// Rendered RGBA8 image (`width * height * 4` bytes).
#[derive(Clone, Debug)]
pub struct RenderImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl RenderImage {
    #[inline]
    pub fn set_pixel(&mut self, x: i32, y: i32, rgb: [u8; 3]) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            let i = (y as usize * self.width + x as usize) * 4;
            self.rgba[i] = rgb[0];
            self.rgba[i + 1] = rgb[1];
            self.rgba[i + 2] = rgb[2];
            self.rgba[i + 3] = 255;
        }
    }

    #[inline]
    pub fn blend_pixel(&mut self, x: i32, y: i32, rgb: [u8; 3], alpha: f32) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            let i = (y as usize * self.width + x as usize) * 4;
            let inv = 1.0 - alpha;
            self.rgba[i] = (self.rgba[i] as f32 * inv + rgb[0] as f32 * alpha) as u8;
            self.rgba[i + 1] = (self.rgba[i + 1] as f32 * inv + rgb[1] as f32 * alpha) as u8;
            self.rgba[i + 2] = (self.rgba[i + 2] as f32 * inv + rgb[2] as f32 * alpha) as u8;
            self.rgba[i + 3] = 255;
        }
    }
}

/// Write an RGBA8 `RenderImage` as a standard valid PNG file (zero extra dependencies).
pub fn write_png(path: &Path, img: &RenderImage) -> std::io::Result<()> {
    // Reserve the fixed header and IDAT length, then compress straight into
    // the output. No second compressed-frame allocation or IDAT copy.
    let mut out = Vec::with_capacity(img.rgba.len() / 2 + 128);
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    // IHDR: width, height, bit_depth=8, color_type=6 (RGBA), comp=0, filter=0, interlace=0
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(img.width as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(img.height as u32).to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    write_png_chunk(&mut out, b"IHDR", &ihdr);

    // IDAT: zlib-compressed scanlines with filter byte 0 per row.
    let start = out.len();
    out.extend_from_slice(b"\0\0\0\0IDAT");
    let mut enc = ZlibEncoder::new(&mut out, Compression::fast());
    for row in img.rgba.chunks_exact(img.width * 4) {
        enc.write_all(&[0])?;
        enc.write_all(row)?;
    }
    enc.finish()?;
    finish_chunk(&mut out, start);

    // IEND
    write_png_chunk(&mut out, b"IEND", &[]);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, out)
}

fn write_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    finish_chunk(out, start);
}

fn finish_chunk(out: &mut Vec<u8>, start: usize) {
    let len = (out.len() - start - 8) as u32;
    out[start..start + 4].copy_from_slice(&len.to_be_bytes());
    let mut crc = flate2::Crc::new();
    crc.update(&out[start + 4..]);
    out.extend_from_slice(&crc.sum().to_be_bytes());
}
