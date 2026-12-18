mod scan;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Color32, ColorImage, Pos2, Rect as ScreenRect, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Vec2,
};
use scan::{AutoScan, Frame, Msg, Rect};

/// Frames to wait before taking the --screenshot picture (about 4 seconds).
const SHOT_AFTER_FRAMES: u32 = 120;
/// Safety stop so a failed picture never leaves the window open.
const SHOT_GIVE_UP_FRAMES: u32 = 900;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    let shot = args
        .iter()
        .position(|a| a == "--screenshot")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);

    // Phone-sized portrait window.
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Scan")
        .with_inner_size([390.0, 844.0]);
    let mut options = eframe::NativeOptions::default();
    if shot.is_some() {
        // Check mode: open without taking focus and stay behind other windows.
        viewport = viewport.with_active(false);
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
        #[cfg(target_os = "macos")]
        {
            options.event_loop_builder = Some(Box::new(|builder| {
                use winit::platform::macos::EventLoopBuilderExtMacOS;
                builder.with_activate_ignoring_other_apps(false);
            }));
        }
    }
    options.viewport = viewport;

    eframe::run_native(
        "Scan",
        options,
        Box::new(move |_cc| Ok(Box::new(App::new(shot)))),
    )
}

/// Where finished scans are saved: Documents/Scan-App in the user's folder.
fn scans_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Documents").join("Scan-App")
}

fn save_png(img: &ColorImage, path: &PathBuf) {
    let [w, h] = img.size();
    match image::RgbaImage::from_raw(w as u32, h as u32, img.as_raw().to_vec()) {
        Some(buf) => {
            if let Err(e) = buf.save(path) {
                eprintln!("screenshot save failed: {e}");
            }
        }
        None => eprintln!("screenshot has an unexpected size"),
    }
}

struct Page {
    frame: Frame,
    tex: TextureHandle,
}

struct App {
    rx: mpsc::Receiver<Msg>,
    demo: bool,
    demo_t: f32,
    preview: Option<TextureHandle>,
    preview_size: [f32; 2],
    last: Option<Frame>,
    found: Option<Rect>,
    auto: AutoScan,
    auto_on: bool,
    pages: Vec<Page>,
    status: String,
    shot: Option<PathBuf>,
    shot_sent: bool,
    shot_done: Arc<AtomicBool>,
    frames: u32,
}

impl App {
    fn new(shot: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        // Check mode always uses the stand-in picture so the result is the same every time.
        let demo = shot.is_some();
        if !demo {
            scan::start_camera(tx);
        }
        Self {
            rx,
            demo,
            demo_t: 0.0,
            preview: None,
            preview_size: [0.0, 0.0],
            last: None,
            found: None,
            auto: AutoScan::new(),
            auto_on: true,
            pages: Vec::new(),
            status: if demo { "Testbild – ohne Kamera".into() } else { "Kamera wird gestartet…".into() },
            shot,
            shot_sent: false,
            shot_done: Arc::new(AtomicBool::new(false)),
            frames: 0,
        }
    }

    /// Looks at one new picture: finds the page, captures it when automatic mode says so, and shows it.
    fn process(&mut self, ctx: &egui::Context, frame: Frame) {
        self.found = scan::find_page(&frame);
        if let Some(r) = self.auto.update(self.found) {
            if self.auto_on {
                let page = scan::crop(&frame, r);
                self.add_page(ctx, page);
            }
        }
        let image = ColorImage::from_rgb([frame.w as usize, frame.h as usize], &frame.rgb);
        self.preview_size = [frame.w as f32, frame.h as f32];
        let tex = self
            .preview
            .get_or_insert_with(|| ctx.load_texture("preview", ColorImage::filled([1, 1], Color32::BLACK), TextureOptions::LINEAR));
        tex.set(image, TextureOptions::LINEAR);
        self.last = Some(frame);
    }

    fn add_page(&mut self, ctx: &egui::Context, frame: Frame) {
        let image = ColorImage::from_rgb([frame.w as usize, frame.h as usize], &frame.rgb);
        let tex = ctx.load_texture(format!("page{}", self.pages.len()), image, TextureOptions::LINEAR);
        self.pages.push(Page { frame, tex });
        self.status = format!("{} Seite(n) im Stapel", self.pages.len());
    }

    fn save_pages(&mut self) {
        let dir = scans_dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.status = format!("Ordner konnte nicht angelegt werden: {e}");
            return;
        }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let mut saved = 0;
        for (i, page) in self.pages.iter().enumerate() {
            let Some(img) = image::RgbImage::from_raw(page.frame.w, page.frame.h, page.frame.rgb.clone()) else {
                continue;
            };
            let path = dir.join(format!("scan-{stamp}-{}.png", i + 1));
            if let Err(e) = img.save(&path) {
                self.status = format!("Speichern fehlgeschlagen: {e}");
                return;
            }
            saved += 1;
        }
        self.status = format!("{saved} Seite(n) gespeichert in Dokumente/Scan-App");
    }

    fn hint(&self) -> String {
        if !self.auto_on {
            "Automatik aus – tippe auf „Jetzt aufnehmen“".into()
        } else if self.found.is_none() {
            "Lege ein Blatt flach vor die Kamera".into()
        } else if self.auto.armed() {
            format!("Seite erkannt – halte still… {:.0} %", self.auto.progress() * 100.0)
        } else {
            "Seite gespeichert – nimm das Blatt weg für die nächste".into()
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        // Keep drawing even when the window is not focused, so checks always get a picture.
        ctx.request_repaint_after(Duration::from_millis(33));

        let mut newest = None;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Frame(f) => {
                    self.demo = false;
                    newest = Some(f);
                }
                Msg::Error(e) => {
                    self.demo = true;
                    self.status = format!("{e} – Testbild läuft");
                }
            }
        }
        if self.demo {
            newest = Some(scan::demo_frame(self.demo_t));
            self.demo_t += 1.0 / 30.0;
        }
        if let Some(f) = newest {
            self.process(ctx, f);
        }

        let (mut capture, mut save, mut clear) = (false, false, false);
        egui::Panel::top("top").show_inside(ui, |ui| {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.heading("Scan");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.selectable_label(self.auto_on, "Automatisch").clicked() {
                        self.auto_on = !self.auto_on;
                    }
                });
            });
            ui.add_space(8.0);
        });

        egui::Panel::bottom("bottom").show_inside(ui, |ui| {
            ui.add_space(6.0);
            ui.label(self.hint());
            if self.auto_on && self.found.is_some() && self.auto.armed() {
                ui.add(egui::ProgressBar::new(self.auto.progress()));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                capture = ui.add_sized([170.0, 44.0], egui::Button::new("Jetzt aufnehmen")).clicked();
                let any = !self.pages.is_empty();
                save = ui.add_enabled(any, egui::Button::new(format!("Speichern ({})", self.pages.len()))).clicked();
                clear = ui.add_enabled(any, egui::Button::new("Leeren")).clicked();
            });
            if !self.status.is_empty() {
                ui.label(egui::RichText::new(&self.status).small());
            }
            ui.add_space(4.0);
            egui::ScrollArea::horizontal().show(ui, |ui| {
                ui.horizontal(|ui| {
                    for page in &self.pages {
                        let [w, h] = page.tex.size();
                        let th = 80.0;
                        let tw = th * w as f32 / h.max(1) as f32;
                        ui.add(egui::Image::new(&page.tex).fit_to_exact_size(Vec2::new(tw, th)));
                    }
                });
            });
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show_inside(ui, |ui| {
            let area = ui.available_rect_before_wrap();
            ui.painter().rect_filled(area, 12.0, Color32::BLACK);
            if let Some(tex) = &self.preview {
                let [w, h] = self.preview_size;
                let s = (area.width() / w).min(area.height() / h);
                let img = ScreenRect::from_center_size(area.center(), Vec2::new(w * s, h * s));
                ui.painter().image(
                    tex.id(),
                    img,
                    ScreenRect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                if let Some(r) = self.found {
                    let to = |x: u32, y: u32| img.min + Vec2::new(x as f32 * s, y as f32 * s);
                    let outline = ScreenRect::from_min_max(to(r.x0, r.y0), to(r.x1, r.y1));
                    ui.painter().rect_stroke(
                        outline,
                        4.0,
                        Stroke::new(3.0, Color32::from_rgb(80, 220, 120)),
                        StrokeKind::Outside,
                    );
                }
            }
        });

        if capture {
            let page = self.last.as_ref().map(|f| {
                scan::crop(f, self.found.unwrap_or(Rect { x0: 0, y0: 0, x1: f.w, y1: f.h }))
            });
            if let Some(page) = page {
                self.add_page(ctx, page);
            }
        }
        if save {
            self.save_pages();
        }
        if clear {
            self.pages.clear();
            self.status = "Stapel geleert".into();
        }

        if let Some(path) = self.shot.clone() {
            self.frames += 1;
            if !self.shot_sent && self.frames >= SHOT_AFTER_FRAMES {
                self.shot_sent = true;
                let done = self.shot_done.clone();
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(
                    move |img| {
                        save_png(&img, &path);
                        done.store(true, Ordering::SeqCst);
                    },
                )));
            }
            if self.shot_done.load(Ordering::SeqCst) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if self.frames > SHOT_GIVE_UP_FRAMES {
                eprintln!("screenshot was not saved");
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}
