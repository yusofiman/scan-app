use std::sync::mpsc::Sender;
use std::time::Duration;

use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{CameraIndex, RequestedFormat, RequestedFormatType};

/// Frames per second the auto-scan expects; STILL_FRAMES is about 1.5 seconds at this rate.
pub const STILL_FRAMES: u32 = 45;

#[derive(Clone)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub rgb: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

pub enum Msg {
    Frame(Frame),
    Error(String),
}

/// Opens the first camera on its own thread so the window never waits for it.
pub fn start_camera(tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let fmt = RequestedFormat::new::<RgbFormat>(RequestedFormatType::AbsoluteHighestFrameRate);
        let mut cam = match nokhwa::Camera::new(CameraIndex::Index(0), fmt) {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(Msg::Error(format!("Keine Kamera gefunden ({e})")));
                return;
            }
        };
        if let Err(e) = cam.open_stream() {
            let _ = tx.send(Msg::Error(format!("Kamera startet nicht ({e})")));
            return;
        }
        loop {
            let Ok(buffer) = cam.frame() else {
                std::thread::sleep(Duration::from_millis(30));
                continue;
            };
            let Ok(img) = buffer.decode_image::<RgbFormat>() else { continue };
            let frame = Frame { w: img.width(), h: img.height(), rgb: img.into_raw() };
            if tx.send(Msg::Frame(frame)).is_err() {
                break;
            }
        }
    });
}

/// Finds the bright sheet of paper on a darker background.
/// shortcut: fixed brightness rule (average + 25) and no corner fit, so it needs a light page on a darker surface; upgrade to a real edge detector for other lighting.
pub fn find_page(f: &Frame) -> Option<Rect> {
    const STEP: usize = 4;
    let (w, h) = (f.w as usize, f.h as usize);
    let (gw, gh) = (w / STEP, h / STEP);
    if gw < 8 || gh < 8 {
        return None;
    }
    let mut grid = vec![0u32; gw * gh];
    let mut sum = 0u64;
    for gy in 0..gh {
        for gx in 0..gw {
            let i = (gy * STEP * w + gx * STEP) * 3;
            let v = (f.rgb[i] as u32 + f.rgb[i + 1] as u32 + f.rgb[i + 2] as u32) / 3;
            grid[gy * gw + gx] = v;
            sum += v as u64;
        }
    }
    let limit = (sum / (gw * gh) as u64) as u32 + 25;
    let bright = |gx: usize, gy: usize| grid[gy * gw + gx] > limit;
    let cols: Vec<usize> = (0..gw)
        .filter(|&gx| (0..gh).filter(|&gy| bright(gx, gy)).count() >= gh / 5)
        .collect();
    let rows: Vec<usize> = (0..gh)
        .filter(|&gy| (0..gw).filter(|&gx| bright(gx, gy)).count() >= gw / 5)
        .collect();
    let (Some(&cx0), Some(&cx1)) = (cols.first(), cols.last()) else { return None };
    let (Some(&ry0), Some(&ry1)) = (rows.first(), rows.last()) else { return None };
    if cx1 - cx0 < gw / 4 || ry1 - ry0 < gh / 4 {
        return None;
    }
    Some(Rect {
        x0: (cx0 * STEP) as u32,
        y0: (ry0 * STEP) as u32,
        x1: ((cx1 + 1) * STEP).min(w) as u32,
        y1: ((ry1 + 1) * STEP).min(h) as u32,
    })
}

pub fn crop(f: &Frame, r: Rect) -> Frame {
    let w = f.w as usize;
    let rw = (r.x1 - r.x0) as usize;
    let mut rgb = Vec::with_capacity(rw * (r.y1 - r.y0) as usize * 3);
    for y in r.y0..r.y1 {
        let start = (y as usize * w + r.x0 as usize) * 3;
        rgb.extend_from_slice(&f.rgb[start..start + rw * 3]);
    }
    Frame { w: r.x1 - r.x0, h: r.y1 - r.y0, rgb }
}

/// Decides when a page has been held still long enough to capture it.
pub struct AutoScan {
    last: Option<Rect>,
    still: u32,
    missing: u32,
    armed: bool,
}

impl AutoScan {
    pub fn new() -> Self {
        Self { last: None, still: 0, missing: 0, armed: true }
    }

    /// Returns the page to capture once it has been still long enough.
    /// After a capture it waits until the sheet is taken away before capturing again.
    pub fn update(&mut self, found: Option<Rect>) -> Option<Rect> {
        let Some(r) = found else {
            self.last = None;
            self.still = 0;
            self.missing += 1;
            if self.missing > 30 {
                self.armed = true;
            }
            return None;
        };
        self.missing = 0;
        let same = self.last.is_some_and(|l| close(l, r));
        self.still = if same { self.still + 1 } else { 0 };
        self.last = Some(r);
        if self.armed && self.still >= STILL_FRAMES {
            self.armed = false;
            self.still = 0;
            return Some(r);
        }
        None
    }

    pub fn progress(&self) -> f32 {
        (self.still as f32 / STILL_FRAMES as f32).min(1.0)
    }

    pub fn armed(&self) -> bool {
        self.armed
    }
}

fn close(a: Rect, b: Rect) -> bool {
    let near = |p: u32, q: u32| p.abs_diff(q) <= 12;
    near(a.x0, b.x0) && near(a.y0, b.y0) && near(a.x1, b.x1) && near(a.y1, b.y1)
}

/// Stand-in picture when no camera is found: a sheet of paper on a dark table that slides in and out.
pub fn demo_frame(t: f32) -> Frame {
    let (w, h) = (640usize, 480usize);
    let mut rgb = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let v = 30 + (x * 40 / w) as u8;
            let i = (y * w + x) * 3;
            rgb[i] = v;
            rgb[i + 1] = v + 6;
            rgb[i + 2] = v + 14;
        }
    }
    if t % 6.0 < 4.5 {
        let sway = (t * 0.8).sin() * 6.0;
        let (x0, x1) = ((150.0 + sway) as usize, (490.0 + sway) as usize);
        let (y0, y1) = (90usize, 400usize);
        for y in y0..y1 {
            for x in x0..x1 {
                let row = (y - y0) % 36;
                let text = row > 8 && row < 16 && x > x0 + 30 && x < x1 - 30;
                let v = if text { 120 } else { 245 };
                let i = (y * w + x) * 3;
                rgb[i] = v;
                rgb[i + 1] = v;
                rgb[i + 2] = v;
            }
        }
    }
    Frame { w: w as u32, h: h as u32, rgb }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_page_and_captures_once_when_still() {
        assert!(find_page(&demo_frame(1.0)).is_some());
        let mut auto = AutoScan::new();
        let mut captures = 0;
        for _ in 0..(STILL_FRAMES + 10) {
            if auto.update(find_page(&demo_frame(1.0))).is_some() {
                captures += 1;
            }
        }
        assert_eq!(captures, 1);
    }

    #[test]
    fn no_page_means_no_capture() {
        assert!(find_page(&demo_frame(5.0)).is_none());
    }
}
