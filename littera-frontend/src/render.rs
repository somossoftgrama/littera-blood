//! CPU text renderer for the blood grid.
//!
//! Shapes glyphs with cosmic-text, rasterizes them with swash, and composites
//! them into an RGBA buffer. This is the reference path used by tests and the
//! PNG snapshot; the GPU pipeline draws the same quads.

use cosmic_text::{
    Attrs, Buffer, CacheKey, Family, FontSystem, LayoutGlyph, Metrics, Shaping, SwashCache,
    SwashContent, Wrap,
};

use crate::Cell;

/// Ordered monospace families per platform, mirroring the rust build defaults.
pub fn platform_families() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["Cascadia Mono", "Cascadia Code", "Consolas", "Courier New"]
    }
    #[cfg(target_os = "macos")]
    {
        &["Menlo", "Monaco", "SF Mono", "Courier New"]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        &[
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Ubuntu Mono",
            "FreeMono",
            "Courier New",
        ]
    }
}

/// Register fonts shipped outside the system font directories.
fn load_extra_fonts(font_system: &mut FontSystem) {
    #[cfg(target_os = "macos")]
    {
        for path in [
            "/System/Applications/Utilities/Terminal.app/Contents/Resources/Fonts",
            "/Applications/Xcode.app/Contents/SharedFrameworks/DVTKit.framework/Resources/Fonts",
        ] {
            let p = std::path::Path::new(path);
            if p.is_dir() {
                font_system.db_mut().load_fonts_dir(p);
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = font_system;
}

/// Pick the first available family: the requested one, then the platform list.
/// `None` means "let the shaper pick any monospace face".
pub fn resolve_family(font_system: &FontSystem, requested: &str) -> Option<String> {
    let mut names: Vec<&str> = Vec::new();
    let trimmed = requested.trim();
    if !trimmed.is_empty() {
        names.push(trimmed);
    }
    names.extend_from_slice(platform_families());
    for name in names {
        if name.eq_ignore_ascii_case("monospace") {
            return None;
        }
        let found = font_system.db().faces().any(|f| {
            f.families
                .iter()
                .any(|(fam, _)| fam.eq_ignore_ascii_case(name))
        });
        if found {
            return Some(name.to_string());
        }
    }
    None
}

/// Colors for the terminal, as RGB triples.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub bg: [u8; 3],
    pub fg: [u8; 3],
    pub cursor: [u8; 3],
    pub selection: [u8; 3],
}

impl Default for Theme {
    fn default() -> Theme {
        // Defaults match the rust build's `littera-config`.
        Theme {
            bg: [0x14, 0x14, 0x16],
            fg: [0xd8, 0xd8, 0xd8],
            cursor: [0xd8, 0xd8, 0xd8],
            selection: [0x3a, 0x4a, 0x6a],
        }
    }
}

/// Convert one sRGB channel to linear light (matches `littera-render`).
pub fn srgb_channel_to_linear(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// A vertex color for the target surface: linear when the surface is sRGB.
pub fn color_f32(rgb: [u8; 3], srgb_target: bool) -> [f32; 4] {
    if srgb_target {
        [
            srgb_channel_to_linear(rgb[0]),
            srgb_channel_to_linear(rgb[1]),
            srgb_channel_to_linear(rgb[2]),
            1.0,
        ]
    } else {
        [
            rgb[0] as f32 / 255.0,
            rgb[1] as f32 / 255.0,
            rgb[2] as f32 / 255.0,
            1.0,
        ]
    }
}

impl Theme {
    /// Build a theme from the config file, keeping defaults for bad colors.
    pub fn from_config(cfg: &crate::config::ThemeConfig) -> Theme {
        let base = Theme::default();
        Theme {
            bg: crate::config::parse_color(&cfg.background).unwrap_or(base.bg),
            fg: crate::config::parse_color(&cfg.foreground).unwrap_or(base.fg),
            cursor: crate::config::parse_color(&cfg.cursor).unwrap_or(base.cursor),
            selection: crate::config::parse_color(&cfg.selection).unwrap_or(base.selection),
        }
    }
}

pub struct GridRenderer {
    font_system: FontSystem,
    swash: SwashCache,
    family: Option<String>,
    font_size_px: f32,
    cell_w: f32,
    cell_h: f32,
    ascent: f32,
}

/// A single rasterized glyph ready to be packed into an atlas.
pub struct RasterGlyph {
    pub w: u32,
    pub h: u32,
    /// Horizontal offset from the pen position.
    pub left: i32,
    /// Vertical offset from the baseline (positive is up).
    pub top: i32,
    pub is_color: bool,
    /// RGBA, `w * h * 4` bytes. Mask glyphs are white with coverage in alpha.
    pub data: Vec<u8>,
}

impl GridRenderer {
    /// `scale` is the device pixel ratio (2.0 on Retina displays).
    pub fn new(family: &str, font_size: f32, scale: f32) -> GridRenderer {
        let mut font_system = FontSystem::new();
        load_extra_fonts(&mut font_system);
        let resolved = resolve_family(&font_system, family);
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let font_size_px = (font_size * scale).max(1.0);
        let cell_h = (font_size * 1.25 * scale).max(1.0);

        let attrs = match resolved.as_deref() {
            Some(name) => Attrs::new().family(Family::Name(name)),
            None => Attrs::new().family(Family::Monospace),
        };
        let mut buffer = Buffer::new(&mut font_system, Metrics::new(font_size_px, cell_h));
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, None);
        buffer.set_text("0123456789", &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut font_system, false);

        let mut advance = 0.0f32;
        if let Some(run) = buffer.layout_runs().next() {
            for glyph in run.glyphs.iter() {
                advance += glyph.w;
            }
        }
        let cell_w = if advance > 0.0 {
            advance / 10.0
        } else {
            font_size_px * 0.6
        };

        GridRenderer {
            font_system,
            swash: SwashCache::new(),
            family: resolved,
            font_size_px,
            cell_w,
            cell_h,
            ascent: font_size_px * 0.8,
        }
    }

    /// The family actually used for shaping (None means generic monospace).
    pub fn resolved_family(&self) -> Option<&str> {
        self.family.as_deref()
    }

    pub fn cell_size(&self) -> (f32, f32) {
        (self.cell_w, self.cell_h)
    }

    /// Distance from the top of a cell to the text baseline.
    pub fn ascent(&self) -> f32 {
        self.ascent
    }

    fn shape(&mut self, text: &str) -> Vec<LayoutGlyph> {
        let attrs = match self.family.as_deref() {
            Some(name) => Attrs::new().family(Family::Name(name)),
            None => Attrs::new().family(Family::Monospace),
        };
        let metrics = Metrics::new(self.font_size_px, self.cell_h);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, None);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);
        let mut glyphs = Vec::new();
        if let Some(run) = buffer.layout_runs().next() {
            glyphs.extend(run.glyphs.iter().cloned());
        }
        glyphs
    }

    /// Shape and rasterize a single character into RGBA pixels.
    pub fn rasterize(&mut self, ch: char) -> Option<RasterGlyph> {
        let glyphs = self.shape(&ch.to_string());
        let glyph = glyphs.first()?;
        let (key, _gx, _gy) = CacheKey::new(
            glyph.font_id,
            glyph.glyph_id,
            glyph.font_size,
            (0.0, 0.0),
            glyph.font_weight,
            glyph.cache_key_flags,
        );
        let image = match self.swash.get_image(&mut self.font_system, key) {
            Some(img) => img.clone(),
            None => return None,
        };
        let (w, h) = (image.placement.width, image.placement.height);
        if w == 0 || h == 0 {
            return None;
        }
        let is_color = matches!(image.content, SwashContent::Color);
        let data = match image.content {
            SwashContent::Color => image.data.clone(),
            SwashContent::Mask => {
                let mut out = vec![0u8; (w * h * 4) as usize];
                for (i, a) in image.data.iter().enumerate() {
                    let o = i * 4;
                    out[o] = 0xff;
                    out[o + 1] = 0xff;
                    out[o + 2] = 0xff;
                    out[o + 3] = *a;
                }
                out
            }
            SwashContent::SubpixelMask => return None,
        };
        Some(RasterGlyph {
            w,
            h,
            left: image.placement.left,
            top: image.placement.top,
            is_color,
            data,
        })
    }

    /// Render `cells` (row-major, `cols` per row) into a tightly packed RGBA
    /// buffer. Returns `(width_px, height_px, rgba)`.
    pub fn render(
        &mut self,
        cells: &[Cell],
        cols: usize,
        rows: usize,
        theme: Theme,
    ) -> (u32, u32, Vec<u8>) {
        let width = (self.cell_w * cols as f32).ceil().max(1.0) as u32;
        let height = (self.cell_h * rows as f32).ceil().max(1.0) as u32;
        let mut img = vec![0u8; (width as usize) * (height as usize) * 4];
        for px in img.chunks_exact_mut(4) {
            px[0] = theme.bg[0];
            px[1] = theme.bg[1];
            px[2] = theme.bg[2];
            px[3] = 0xff;
        }

        for row in 0..rows {
            for col in 0..cols {
                let cell = cells[row * cols + col];
                let Some(ch) = char::from_u32(cell.ch) else {
                    continue;
                };
                if ch == ' ' || ch == '\0' {
                    continue;
                }
                let glyphs = self.shape(&ch.to_string());
                let pen_x = col as f32 * self.cell_w;
                let baseline = row as f32 * self.cell_h + self.ascent;

                for glyph in &glyphs {
                    let pos = (pen_x + glyph.x, baseline + glyph.y);
                    let (key, gx, gy) = CacheKey::new(
                        glyph.font_id,
                        glyph.glyph_id,
                        glyph.font_size,
                        pos,
                        glyph.font_weight,
                        glyph.cache_key_flags,
                    );
                    let Some(image) = self.swash.get_image(&mut self.font_system, key) else {
                        continue;
                    };
                    let (w, h) = (image.placement.width as i32, image.placement.height as i32);
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let x0 = gx + image.placement.left;
                    let y0 = gy - image.placement.top;
                    match image.content {
                        SwashContent::Mask => {
                            for gy_i in 0..h {
                                let py = y0 + gy_i;
                                if py < 0 || py >= height as i32 {
                                    continue;
                                }
                                for gx_i in 0..w {
                                    let px_i = x0 + gx_i;
                                    if px_i < 0 || px_i >= width as i32 {
                                        continue;
                                    }
                                    let idx = (gy_i * w + gx_i) as usize;
                                    let a = image.data[idx] as u32;
                                    if a == 0 {
                                        continue;
                                    }
                                    let dst =
                                        ((py as usize) * (width as usize) + px_i as usize) * 4;
                                    for c in 0..3 {
                                        let under = img[dst + c] as u32;
                                        let over = theme.fg[c] as u32;
                                        img[dst + c] = ((over * a + under * (255 - a)) / 255) as u8;
                                    }
                                }
                            }
                        }
                        SwashContent::Color => {
                            for gy_i in 0..h {
                                let py = y0 + gy_i;
                                if py < 0 || py >= height as i32 {
                                    continue;
                                }
                                for gx_i in 0..w {
                                    let px_i = x0 + gx_i;
                                    if px_i < 0 || px_i >= width as i32 {
                                        continue;
                                    }
                                    let src = ((gy_i * w + gx_i) * 4) as usize;
                                    let dst =
                                        ((py as usize) * (width as usize) + px_i as usize) * 4;
                                    img[dst..dst + 4].copy_from_slice(&image.data[src..src + 4]);
                                }
                            }
                        }
                        SwashContent::SubpixelMask => {}
                    }
                }
            }
        }

        (width, height, img)
    }
}

/// Write an RGBA buffer to a PNG file.
pub fn write_png(
    path: &std::path::Path,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> std::io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    writer
        .write_image_data(rgba)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink_count(rgba: &[u8], bg: [u8; 3]) -> usize {
        rgba.chunks_exact(4)
            .filter(|px| px[0] != bg[0] || px[1] != bg[1] || px[2] != bg[2])
            .count()
    }

    #[test]
    fn srgb_conversion_round_trips() {
        for v in [0u8, 1, 20, 64, 128, 200, 255] {
            let lin = srgb_channel_to_linear(v);
            let enc = if lin <= 0.0031308 {
                12.92 * lin
            } else {
                1.055 * lin.powf(1.0 / 2.4) - 0.055
            };
            assert!(
                (enc * 255.0 - v as f32).abs() < 1.0,
                "byte {v} came back as {}",
                enc * 255.0
            );
        }
    }

    #[test]
    fn color_f32_only_converts_for_srgb_targets() {
        assert_eq!(color_f32([255, 255, 255], false), [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(color_f32([0, 0, 0], true)[0], 0.0);
        let mid_linear = color_f32([128, 128, 128], true)[0];
        assert!(mid_linear < 128.0 / 255.0);
        assert!((mid_linear - srgb_channel_to_linear(128)).abs() < 1e-6);
    }

    #[test]
    fn theme_from_config_reads_the_colors() {
        let cfg = crate::config::ThemeConfig {
            foreground: "#ffcc66".into(),
            background: "#101820".into(),
            cursor: "#ffcc66".into(),
            selection: "#3a4a6a".into(),
            palette: Vec::new(),
        };
        let theme = Theme::from_config(&cfg);
        assert_eq!(theme.fg, [0xff, 0xcc, 0x66]);
        assert_eq!(theme.bg, [0x10, 0x18, 0x20]);
        assert_eq!(theme.selection, [0x3a, 0x4a, 0x6a]);
    }

    #[test]
    fn platform_list_is_ordered_and_non_empty() {
        let fams = platform_families();
        assert!(!fams.is_empty());
        assert!(fams.iter().all(|f| !f.is_empty()));
    }

    #[test]
    fn unknown_family_falls_back_to_the_platform_default() {
        let mut fs = FontSystem::new();
        load_extra_fonts(&mut fs);
        // A nonsense request resolves to something from the platform list.
        let picked = resolve_family(&fs, "No Such Font 12345");
        let expected = platform_families()
            .iter()
            .any(|f| Some(*f) == picked.as_deref());
        assert!(expected);
    }

    #[test]
    fn known_family_is_honoured() {
        let mut fs = FontSystem::new();
        load_extra_fonts(&mut fs);
        let first = platform_families()[0];
        let picked = resolve_family(&fs, first);
        assert_eq!(picked.as_deref(), Some(first));
    }

    #[test]
    fn renderer_reports_its_resolved_family() {
        let grid = GridRenderer::new("", 14.0, 1.0);
        let fam = grid.resolved_family();
        let expected = resolve_family(&FontSystem::new(), "");
        assert!(fam.is_none() || fam == expected.as_deref());
    }

    #[test]
    fn renders_glyphs_onto_the_background() {
        let mut grid = GridRenderer::new("DejaVu Sans Mono", 14.0, 1.0);
        let mut cells = vec![
            Cell {
                ch: 32,
                fg: 0,
                bg: 0,
                flags: 0,
                link: 0,
            };
            4 * 8
        ];
        cells[0].ch = 'M' as u32;
        cells[1].ch = 'i' as u32;

        let theme = Theme::default();
        let (w, h, rgba) = grid.render(&cells, 8, 4, theme);
        assert!(w > 0 && h > 0);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        assert!(ink_count(&rgba, theme.bg) > 20, "expected glyph pixels");
    }

    #[test]
    fn blank_cells_stay_background() {
        let mut grid = GridRenderer::new("DejaVu Sans Mono", 14.0, 1.0);
        let cells = vec![
            Cell {
                ch: 32,
                fg: 0,
                bg: 0,
                flags: 0,
                link: 0,
            };
            4 * 8
        ];
        let theme = Theme::default();
        let (_w, _h, rgba) = grid.render(&cells, 8, 4, theme);
        assert_eq!(ink_count(&rgba, theme.bg), 0);
    }

    #[test]
    fn cell_box_is_monospaced_and_scaled() {
        let one = GridRenderer::new("DejaVu Sans Mono", 14.0, 1.0).cell_size();
        let two = GridRenderer::new("DejaVu Sans Mono", 14.0, 2.0).cell_size();
        assert!(one.0 > 0.0 && one.1 > 0.0);
        assert!(
            (two.0 - one.0 * 2.0).abs() < 0.01,
            "cell width scales with dpr"
        );
        assert!(
            (two.1 - one.1 * 2.0).abs() < 0.01,
            "cell height scales with dpr"
        );
    }
}
