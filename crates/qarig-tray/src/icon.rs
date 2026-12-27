//! The icon, drawn at whatever size is asked for: a screen with a tick, and a mark for how
//! things stand. The marks differ in shape, not only in colour.

use crate::state::Status;

/// A colour: red, green, blue.
type Rgb = [u8; 3];

const BLUE: Rgb = [20, 86, 240];
const ORANGE: Rgb = [222, 120, 2];
const WHITE: Rgb = [255, 255, 255];

/// What is behind the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Behind {
    /// A light taskbar.
    Light,
    /// A dark taskbar.
    Dark,
}

/// A square picture on a grid of 32, drawn with the distance to each shape's edge.
struct Canvas {
    size: u32,
    rgba: Vec<u8>,
}

impl Canvas {
    fn new(size: u32) -> Self {
        Self {
            size,
            rgba: vec![0; (size * size * 4) as usize],
        }
    }

    /// Calls `change(pixel, coverage)` where `distance` (negative inside) reaches.
    fn paint(&mut self, distance: impl Fn(f32, f32) -> f32, change: impl Fn(&mut [u8], f32)) {
        let scale = self.size as f32 / 32.0;
        for y in 0..self.size {
            for x in 0..self.size {
                let d = distance((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
                let coverage = (0.5 - d * scale).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    let at = ((y * self.size + x) * 4) as usize;
                    change(&mut self.rgba[at..at + 4], coverage);
                }
            }
        }
    }

    fn fill(&mut self, colour: Rgb, alpha: f32, distance: impl Fn(f32, f32) -> f32) {
        self.paint(distance, |pixel, coverage| {
            let over = coverage * alpha;
            let under = f32::from(pixel[3]) / 255.0 * (1.0 - over);
            let all = over + under;
            for (channel, new) in pixel.iter_mut().zip(colour) {
                *channel = ((f32::from(new) * over + f32::from(*channel) * under) / all) as u8;
            }
            pixel[3] = (all * 255.0).round() as u8;
        });
    }

    fn cut(&mut self, distance: impl Fn(f32, f32) -> f32) {
        self.paint(distance, |pixel, coverage| {
            pixel[3] = (f32::from(pixel[3]) * (1.0 - coverage)) as u8;
        });
    }
}

fn circle(cx: f32, cy: f32, radius: f32) -> impl Fn(f32, f32) -> f32 {
    move |x, y| (x - cx).hypot(y - cy) - radius
}

/// A line with round ends.
fn line(from: (f32, f32), to: (f32, f32), width: f32) -> impl Fn(f32, f32) -> f32 {
    move |x, y| {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let along = ((x - from.0) * dx + (y - from.1) * dy) / (dx * dx + dy * dy);
        let along = along.clamp(0.0, 1.0);
        (x - from.0 - along * dx).hypot(y - from.1 - along * dy) - width / 2.0
    }
}

/// The outline of a rectangle with round corners.
fn frame(left: f32, top: f32, right: f32, bottom: f32, width: f32) -> impl Fn(f32, f32) -> f32 {
    const RADIUS: f32 = 3.0;
    move |x, y| {
        let dx = (x - (left + right) / 2.0).abs() - (right - left) / 2.0 + RADIUS;
        let dy = (y - (top + bottom) / 2.0).abs() - (bottom - top) / 2.0 + RADIUS;
        let edge = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - RADIUS;
        edge.abs() - width / 2.0
    }
}

fn screen(canvas: &mut Canvas, colour: Rgb, alpha: f32) {
    canvas.fill(colour, alpha, frame(3.0, 5.0, 29.0, 23.0, 3.0));
    canvas.fill(colour, alpha, line((11.0, 28.0), (21.0, 28.0), 3.0));
    canvas.fill(colour, alpha, line((10.5, 14.0), (14.5, 18.0), 3.0));
    canvas.fill(colour, alpha, line((14.5, 18.0), (21.5, 10.5), 3.0));
}

/// The icon for `status` in the notification area, `size` pixels wide, as RGBA.
pub fn tray(status: Status, behind: Behind, size: u32) -> Vec<u8> {
    let colour = match behind {
        Behind::Light => [31, 35, 41],
        Behind::Dark => WHITE,
    };
    let mut canvas = Canvas::new(size);
    let alpha = if status == Status::Down { 0.5 } else { 1.0 };
    screen(&mut canvas, colour, alpha);
    match status {
        Status::Idle => {}
        Status::Running => {
            canvas.cut(circle(24.5, 23.5, 9.0));
            canvas.fill(BLUE, 1.0, circle(24.5, 23.5, 7.0));
        }
        Status::NeedsYou => {
            canvas.cut(circle(22.5, 22.5, 11.0));
            canvas.fill(ORANGE, 1.0, circle(22.5, 22.5, 9.5));
            canvas.fill(WHITE, 1.0, line((22.5, 17.5), (22.5, 23.0), 3.0));
            canvas.fill(WHITE, 1.0, circle(22.5, 27.5, 1.8));
        }
        Status::Down => {
            canvas.cut(line((4.0, 29.0), (28.0, 3.0), 7.0));
            canvas.fill(colour, 0.8, line((4.0, 29.0), (28.0, 3.0), 3.0));
        }
    }
    canvas.rgba
}

/// The program's own icon, for windows and notifications, readable on any background.
pub fn app(size: u32) -> Vec<u8> {
    let mut canvas = Canvas::new(size);
    screen(&mut canvas, BLUE, 1.0);
    canvas.rgba
}

/// [`app`] as an `.ico` file.
pub fn app_file() -> Vec<u8> {
    const SIZES: [u32; 5] = [16, 24, 32, 48, 64];
    let mut head = vec![0, 0, 1, 0, SIZES.len() as u8, 0];
    let mut pictures = Vec::new();
    let start = head.len() + 16 * SIZES.len();
    for size in SIZES {
        let at = start + pictures.len();
        // A bitmap header: the height counts the mask as well, which stays empty.
        for value in [40, size, size * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
            pictures.extend(value.to_le_bytes());
        }
        let rgba = app(size);
        for row in rgba.chunks_exact(size as usize * 4).rev() {
            for [red, green, blue, alpha] in row.as_chunks().0 {
                pictures.extend([blue, green, red, alpha]);
            }
        }
        pictures.extend(vec![0; (size.div_ceil(32) * 4 * size) as usize]);
        head.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        head.extend(((start + pictures.len() - at) as u32).to_le_bytes());
        head.extend((at as u32).to_le_bytes());
    }
    head.extend(pictures);
    head
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_looks_different() {
        for behind in [Behind::Light, Behind::Dark] {
            for size in [16, 20, 24, 32] {
                let icons = [
                    Status::Down,
                    Status::Idle,
                    Status::Running,
                    Status::NeedsYou,
                ]
                .map(|status| tray(status, behind, size));
                for (i, icon) in icons.iter().enumerate() {
                    assert_eq!(icon.len(), (size * size * 4) as usize);
                    assert!(!icons[i + 1..].contains(icon));
                }
            }
        }
    }

    /// Writes every icon for a look at them: `QARIG_ICONS=<directory> cargo test -p qarig-tray`.
    #[test]
    fn icons_for_a_look() {
        let Some(dir) = std::env::var_os("QARIG_ICONS").map(std::path::PathBuf::from) else {
            return;
        };
        let write = |name: String, pixels: Vec<u8>| {
            std::fs::write(dir.join(name), pixels).unwrap_or_else(|e| panic!("{e}"));
        };
        for size in [16, 20, 24, 32] {
            for behind in [Behind::Light, Behind::Dark] {
                for status in [
                    Status::Idle,
                    Status::Running,
                    Status::NeedsYou,
                    Status::Down,
                ] {
                    let name = format!("{size}-{behind:?}-{status:?}.rgba");
                    write(name, tray(status, behind, size));
                }
            }
        }
        write("qarig.ico".to_owned(), app_file());
    }

    #[test]
    fn the_file_holds_each_size_where_it_says() {
        let file = app_file();
        let number = |at: usize| {
            u32::from_le_bytes([file[at], file[at + 1], file[at + 2], file[at + 3]]) as usize
        };
        let mut end = 6 + 16 * usize::from(file[4]);
        for entry in 0..usize::from(file[4]) {
            let (length, start) = (number(6 + 16 * entry + 8), number(6 + 16 * entry + 12));
            assert_eq!((start, number(start)), (end, 40));
            end = start + length;
        }
        assert_eq!(end, file.len());
    }
}
