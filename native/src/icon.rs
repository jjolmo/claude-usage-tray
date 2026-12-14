//! The tray icon: a dark rounded square with session % over weekly %, or one
//! centred word ("...", "ERR").

use fontdue::{Font, FontSettings};
use std::sync::OnceLock;

fn font() -> &'static Font {
    static FONT: OnceLock<Font> = OnceLock::new();
    FONT.get_or_init(|| Font::from_bytes(&include_bytes!("../assets/DejaVuSans-Bold.ttf")[..], FontSettings::default()).unwrap())
}

struct Canvas {
    size: usize,
    px: Vec<[f32; 4]>, // straight RGBA, 0..1
}

impl Canvas {
    fn new(size: usize) -> Self {
        let mut c = Canvas { size, px: vec![[0.0; 4]; size * size] };
        // Rounded square, antialiased by distance to the corner circle.
        let r = size as f32 / 8.0;
        for y in 0..size {
            for x in 0..size {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let dx = (r - fx).max(fx - (size as f32 - r)).max(0.0);
                let dy = (r - fy).max(fy - (size as f32 - r)).max(0.0);
                let cover = (r - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
                c.px[y * size + x] = [45.0 / 255.0, 45.0 / 255.0, 45.0 / 255.0, cover];
            }
        }
        c
    }

    fn width(text: &str, px: f32) -> f32 {
        text.chars().map(|ch| font().metrics(ch, px).advance_width).sum()
    }

    /// Draws `text` centred in the band y0..y0+h, centring on the digit height.
    fn text(&mut self, text: &str, px: f32, y0: f32, h: f32, rgb: [u8; 3]) {
        let digit = font().metrics('0', px);
        let baseline = y0 + (h + digit.height as f32) / 2.0 + digit.ymin as f32;
        let mut pen = (self.size as f32 - Self::width(text, px)) / 2.0;
        let col = rgb.map(|v| v as f32 / 255.0);
        for ch in text.chars() {
            let (m, bitmap) = font().rasterize(ch, px);
            let left = (pen + m.xmin as f32).round() as i32;
            let top = (baseline - (m.ymin + m.height as i32) as f32).round() as i32;
            for gy in 0..m.height {
                for gx in 0..m.width {
                    let (x, y) = (left + gx as i32, top + gy as i32);
                    if x < 0 || y < 0 || x >= self.size as i32 || y >= self.size as i32 {
                        continue;
                    }
                    let a = bitmap[gy * m.width + gx] as f32 / 255.0;
                    let p = &mut self.px[y as usize * self.size + x as usize];
                    for i in 0..3 {
                        p[i] = p[i] * (1.0 - a) + col[i] * a;
                    }
                    p[3] = p[3].max(a);
                }
            }
            pen += m.advance_width;
        }
    }

    /// ARGB32 in network byte order, as StatusNotifierItem wants it.
    fn into_icon(self) -> ksni::Icon {
        let data = self
            .px
            .iter()
            .flat_map(|p| [p[3], p[0], p[1], p[2]].map(|v| (v * 255.0).round() as u8))
            .collect();
        ksni::Icon { width: self.size as i32, height: self.size as i32, data }
    }
}

fn fit(text: &str, mut px: f32, max_w: f32) -> f32 {
    while Canvas::width(text, px) > max_w && px > 6.0 {
        px -= 0.5;
    }
    px
}

fn render(size: usize, top: &str, bottom: Option<&str>) -> ksni::Icon {
    let mut c = Canvas::new(size);
    let s = size as f32;
    match bottom {
        None => {
            let px = fit(top, s * 0.45, s - 4.0);
            c.text(top, px, 0.0, s, [255, 255, 255]);
        }
        Some(bottom) => {
            let px = fit(top, s * 0.5, s - 3.0).min(fit(bottom, s * 0.5, s - 3.0));
            let half = s / 2.0;
            c.text(top, px, 1.0, half, [130, 210, 255]);
            c.text(bottom, px, half - 1.0, half, [255, 180, 80]);
        }
    }
    c.into_icon()
}

pub fn icons(top: &str, bottom: Option<&str>) -> Vec<ksni::Icon> {
    [32, 64].into_iter().map(|s| render(s, top, bottom)).collect()
}
