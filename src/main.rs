use crossbeam_channel::{bounded, select, Receiver, Sender};
use eframe::egui;
use image::{ImageBuffer, Rgba};
mod encoder;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Config {
    fps: u32,
    width: u32,
    height: u32,
    duration_minutes: Option<u32>, // None = unlimited
    output_path: PathBuf,
}

enum RecorderCommand {
    Stop,
}

struct AppState {
    running: bool,
    progress: f32,
    config: Config,
}

struct RecorderApp {
    state: Arc<Mutex<AppState>>,
    cmd_tx: Option<Sender<RecorderCommand>>,
}

impl Default for RecorderApp {
    fn default() -> Self {
        let cfg = Config {
            fps: 30,
            width: 1280,
            height: 720,
            duration_minutes: None,
            output_path: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("./out")),
        };

        Self {
            state: Arc::new(Mutex::new(AppState { running: false, progress: 0.0, config: cfg })),
            cmd_tx: None,
        }
    }
}

#[cfg(all(windows, feature = "rav1e"))]
fn start_windows_capture(cfg: Config, rx: Receiver<RecorderCommand>, state: Arc<Mutex<AppState>>) {
    use crate::encoder::win_capture;
    use crate::encoder;
    use std::fs;
    thread::spawn(move || {
        let out_dir = cfg.output_path.clone();
        let _ = fs::create_dir_all(&out_dir);
        let mut frame_count: u64 = 0;
        let max_frames = cfg.duration_minutes.map(|m| (m as u64) * 60 * cfg.fps as u64);
        win_capture::capture_loop(|imgbuf| {
            let _ = encoder::encoder_impl::encode_frame_to_ivf(&out_dir, frame_count, &imgbuf);
            frame_count += 1;
            if let Some(max) = max_frames {
                let prog = (frame_count as f32) / (max as f32);
                if let Ok(mut st) = state.lock() {
                    st.progress = prog.min(1.0);
                    if frame_count >= max {
                        st.running = false;
                        st.progress = 0.0;
                        std::process::exit(0);
                    }
                }
            }
        });
    });
}

#[cfg(all(windows, not(feature = "rav1e")))]
fn start_windows_capture(cfg: Config, rx: Receiver<RecorderCommand>, state: Arc<Mutex<AppState>>) {
    use crate::encoder::win_capture;
    use std::fs;
    thread::spawn(move || {
        let out_dir = cfg.output_path.clone();
        let _ = fs::create_dir_all(&out_dir);
        let mut frame_count: u64 = 0;
        let max_frames = cfg.duration_minutes.map(|m| (m as u64) * 60 * cfg.fps as u64);
        win_capture::capture_loop(|imgbuf| {
            // Save PNG for each frame (or call encoder::encode_frame_to_ivf)
            let filename = out_dir.join(format!("frame_{:06}.png", frame_count));
            let _ = imgbuf.save(&filename);
            frame_count += 1;
            if let Some(max) = max_frames {
                let prog = (frame_count as f32) / (max as f32);
                if let Ok(mut st) = state.lock() {
                    st.progress = prog.min(1.0);
                    if frame_count >= max {
                        st.running = false;
                        st.progress = 0.0;
                        std::process::exit(0);
                    }
                }
            }
        });
    });
}

impl eframe::App for RecorderApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Screen Recorder — Prototype");

            let mut st = self.state.lock().unwrap();

            ui.horizontal(|ui| {
                ui.label("FPS");
                ui.add(egui::Slider::new(&mut st.config.fps, 30..=60));
                ui.label(format!("{}", st.config.fps));
            });

            ui.horizontal(|ui| {
                ui.label("Resolution");
                ui.add(egui::DragValue::new(&mut st.config.width).clamp_range(320..=3840));
                ui.label("x");
                ui.add(egui::DragValue::new(&mut st.config.height).clamp_range(240..=2160));
            });

            ui.horizontal(|ui| {
                ui.label("Duration (minutes, 0 = unlimited)");
                let mut minutes = st.config.duration_minutes.unwrap_or(0);
                ui.add(egui::DragValue::new(&mut minutes).clamp_range(0..=120));
                st.config.duration_minutes = if minutes == 0 { None } else { Some(minutes) };
            });

            ui.horizontal(|ui| {
                ui.label("Output path:");
                let mut s = st.config.output_path.to_string_lossy().to_string();
                if ui.text_edit_singleline(&mut s).changed() {
                    st.config.output_path = PathBuf::from(s);
                }
            });

            ui.add_space(8.0);

            ui.horizontal(|ui| {
                if st.running {
                    if ui.button("Stop").clicked() {
                        if let Some(tx) = &self.cmd_tx {
                            let _ = tx.send(RecorderCommand::Stop);
                        }
                    }
                } else if ui.button("Start").clicked() {
                    let cfg = st.config.clone();
                    st.running = true;
                    st.progress = 0.0;
                    let (tx, rx) = bounded::<RecorderCommand>(1);
                    self.cmd_tx = Some(tx.clone());
                    let state = Arc::clone(&self.state);
                    #[cfg(all(windows, feature = "rav1e"))]
                    start_windows_capture(cfg, rx, state);
                    #[cfg(all(windows, not(feature = "rav1e")))]
                    start_windows_capture(cfg, rx, state);
                    #[cfg(not(windows))]
                    start_mock_recorder(cfg, rx, state);
                }
            });

            ui.add_space(8.0);
            ui.label("Progress");
            ui.add(egui::ProgressBar::new(st.progress).show_percentage());
        });
    }
}

fn start_mock_recorder(cfg: Config, rx: Receiver<RecorderCommand>, state: Arc<Mutex<AppState>>) {
    thread::spawn(move || {
        let fps = cfg.fps.max(1);
        let frame_duration = Duration::from_millis(1000 / fps as u64);

        let out_dir = cfg.output_path.clone();
        let _ = std::fs::create_dir_all(&out_dir);

        let start = Instant::now();
        let mut frame_count: u64 = 0;
        let max_frames = cfg.duration_minutes.map(|m| (m as u64) * 60 * fps as u64);

        loop {
            let frame_start = Instant::now();

            select! {
                recv(rx) -> msg => {
                    match msg {
                        Ok(RecorderCommand::Stop) | Err(_) => break,
                    }
                }
                default(Duration::from_millis(0)) => {}
            }

            let w = cfg.width;
            let h = cfg.height;
            let mut imgbuf: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::new(w, h);
            for (x, y, pixel) in imgbuf.enumerate_pixels_mut() {
                let r = (((x as u64 + frame_count) % 256) as u8).wrapping_add((y % 128) as u8);
                let g = (((y as u64 + frame_count) % 256) as u8).wrapping_add((x % 128) as u8);
                let b = ((x as u64 + y as u64 + frame_count) % 256) as u8;
                *pixel = Rgba([r, g, b, 255]);
            }

            // If rav1e feature is enabled, send frames to encoder; otherwise save PNGs as fallback.
            // Try to encode via rav1e if feature enabled; otherwise fallback to PNG.
            match encoder::encoder_impl::encode_frame_to_ivf(&cfg.output_path, frame_count, &imgbuf) {
                Ok(_) => {}
                Err(_) => {
                    let filename = out_dir.join(format!("frame_{:06}.png", frame_count));
                    let _ = imgbuf.save(&filename);
                }
            }

            frame_count += 1;

            if let Some(max) = max_frames {
                let prog = (frame_count as f32) / (max as f32);
                if let Ok(mut st) = state.lock() {
                    st.progress = prog.min(1.0);
                    if frame_count >= max { break; }
                }
            } else {
                if let Ok(mut st) = state.lock() {
                    st.progress = ((start.elapsed().as_secs_f32() / 10.0).sin() + 1.0) * 0.5;
                }
            }

            let elapsed = frame_start.elapsed();
            if elapsed < frame_duration {
                thread::sleep(frame_duration - elapsed);
            }
        }

        if let Ok(mut st) = state.lock() {
            st.running = false;
            st.progress = 0.0;
        }
    });
}

fn main() {
    let native_options = eframe::NativeOptions::default();
    eframe::run_native(
        "Rust Screen Recorder (prototype)",
        native_options,
        Box::new(|_cc| Box::new(RecorderApp::default())),
    );
}
