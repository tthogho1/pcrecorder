use std::path::Path;

#[cfg(feature = "rav1e")]
pub mod encoder_impl {
    use byteorder::{LittleEndian, WriteBytesExt};
    use image::{ImageBuffer, Rgba};
    use rav1e::prelude::*;
    use std::collections::HashMap;
    use std::fs::OpenOptions;
    use std::io::{Seek, SeekFrom, Write};
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};

    // Simple IVF writer helper
    fn write_ivf_header<W: Write + Seek>(w: &mut W, width: u16, height: u16, fps_num: u32, fps_den: u32) -> std::io::Result<()> {
        w.write_all(b"DKIF")?;
        w.write_u16::<LittleEndian>(0)?; // version
        w.write_u16::<LittleEndian>(32)?; // header length
        w.write_all(b"AV01")?; // fourcc
        w.write_u16::<LittleEndian>(width)?;
        w.write_u16::<LittleEndian>(height)?;
        w.write_u32::<LittleEndian>(fps_num)?;
        w.write_u32::<LittleEndian>(fps_den)?;
        w.write_u32::<LittleEndian>(0)?; // num frames (will be patched on Drop)
        Ok(())
    }

    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();

    struct Session {
        file: std::fs::File,
        ctx: Context<u8>,
        frame_count: u32,
        width: usize,
        height: usize,
        fps_num: u32,
        fps_den: u32,
    }

    impl Session {
        fn new<P: AsRef<Path>>(out_dir: P, width: usize, height: usize, fps_num: u32, fps_den: u32) -> Result<Self, Box<dyn std::error::Error>> {
            let ivf_path = out_dir.as_ref().join("out.ivf");
            let mut file = OpenOptions::new().create(true).read(true).write(true).open(&ivf_path)?;

            let metadata = file.metadata()?;
            if metadata.len() == 0 {
                write_ivf_header(&mut file, width as u16, height as u16, fps_num, fps_den)?;
            }

            // Encoder config
            let mut enc_cfg = EncoderConfig::default();
            enc_cfg.width = width;
            enc_cfg.height = height;
            enc_cfg.time_base = Rational::new(fps_den as u64, fps_num as u64);

            let cfg = Config::new().with_encoder_config(enc_cfg);
            let ctx: Context<u8> = cfg.new_context()?;

            Ok(Session { file, ctx, frame_count: 0, width, height, fps_num, fps_den })
        }

        fn encode(&mut self, pts: u64, imgbuf: &ImageBuffer<Rgba<u8>, Vec<u8>>) -> Result<(), Box<dyn std::error::Error>> {
            // Convert RGBA -> YUV420 (simple BT.601-ish conversion)
            let w = self.width;
            let h = self.height;

            let mut y_plane = vec![0u8; w * h];
            let cw = (w + 1) / 2;
            let ch = (h + 1) / 2;
            let mut u_plane = vec![128u8; cw * ch];
            let mut v_plane = vec![128u8; cw * ch];

            for yy in 0..h {
                for xx in 0..w {
                    let p = imgbuf.get_pixel(xx as u32, yy as u32);
                    let r = p[0] as f32;
                    let g = p[1] as f32;
                    let b = p[2] as f32;
                    let yval = (0.299 * r + 0.587 * g + 0.114 * b).round() as u8;
                    y_plane[yy * w + xx] = yval;
                }
            }

            // Chroma: average 2x2 blocks
            for cy in 0..ch {
                for cx in 0..cw {
                    let mut ur = 0f32;
                    let mut vr = 0f32;
                    let mut cnt = 0f32;
                    for by in 0..2 {
                        for bx in 0..2 {
                            let x = cx * 2 + bx;
                            let y = cy * 2 + by;
                            if x < w && y < h {
                                let p = imgbuf.get_pixel(x as u32, y as u32);
                                let r = p[0] as f32;
                                let g = p[1] as f32;
                                let b = p[2] as f32;
                                let u = (-0.14713 * r - 0.28886 * g + 0.436 * b) + 128.0;
                                let v = (0.615 * r - 0.51499 * g - 0.10001 * b) + 128.0;
                                ur += u;
                                vr += v;
                                cnt += 1.0;
                            }
                        }
                    }
                    let u = (ur / cnt).clamp(0.0, 255.0) as u8;
                    let v = (vr / cnt).clamp(0.0, 255.0) as u8;
                    u_plane[cy * cw + cx] = u;
                    v_plane[cy * cw + cx] = v;
                }
            }

            let mut frame = self.ctx.new_frame();
            frame.planes[0].copy_from_raw_u8(&y_plane, w, 1);
            frame.planes[1].copy_from_raw_u8(&u_plane, cw, 1);
            frame.planes[2].copy_from_raw_u8(&v_plane, cw, 1);

            self.ctx.send_frame(frame)?;

            // Collect packets
            loop {
                match self.ctx.receive_packet() {
                    Ok(pkt) => {
                        let data = &pkt.data;
                        self.file.seek(SeekFrom::End(0))?;
                        self.file.write_u32::<LittleEndian>(data.len() as u32)?;
                        self.file.write_u64::<LittleEndian>(pts)?;
                        self.file.write_all(data)?;
                        self.frame_count = self.frame_count.wrapping_add(1);
                    }
                    Err(rav1e::EncoderStatus::NeedMoreData) => break,
                    Err(rav1e::EncoderStatus::Encoded) => continue,
                    Err(rav1e::EncoderStatus::LimitReached) => break,
                    Err(e) => return Err(format!("rav1e encode error: {}", e).into()),
                }
            }

            Ok(())
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // Try to write final frame count into header (best-effort)
            if let Ok(_) = self.file.seek(SeekFrom::Start(24)) {
                let _ = self.file.write_u32::<LittleEndian>(self.frame_count);
            }
        }
    }

    // Encode a single RGBA image buffer to AV1 and append to an IVF file.
    // This function creates or reuses a session per output path.
    pub fn encode_frame_to_ivf<P: AsRef<Path>>(out_path: P, frame_index: u64, imgbuf: &ImageBuffer<Rgba<u8>, Vec<u8>>) -> Result<(), Box<dyn std::error::Error>> {
        let key = out_path.as_ref().to_string_lossy().to_string();
        let map_lock = SESSIONS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut map = map_lock.lock().unwrap();

        if !map.contains_key(&key) {
            let sess = Session::new(out_path.as_ref(), imgbuf.width() as usize, imgbuf.height() as usize, 30, 1)?;
            map.insert(key.clone(), sess);
        }

        if let Some(sess) = map.get_mut(&key) {
            sess.encode(frame_index, imgbuf)?;
        }

        Ok(())
    }
}


#[cfg(all(windows, not(feature = "rav1e")))]
pub fn encode_frame_to_ivf<P: AsRef<std::path::Path>>(_out_path: P, _frame_index: u64, _imgbuf: &image::ImageBuffer<image::Rgba<u8>, Vec<u8>>) -> Result<(), Box<dyn std::error::Error>> {
    use std::fs::File;
    use std::io::Write;
    // Windows用: ダミーでPNGとして保存する例（本来はDXGI等でキャプチャし、ここで保存/エンコードする）
    // 実際の画面キャプチャは別途実装が必要
    let path = _out_path.as_ref().join(format!("frame_{:06}.png", _frame_index));
    let mut file = File::create(path)?;
    let png_bytes = {
        let mut buf = Vec::new();
        image::codecs::png::PngEncoder::new(&mut buf)
            .encode(
                _imgbuf,
                _imgbuf.width(),
                _imgbuf.height(),
                image::ColorType::Rgba8,
            )?;
        buf
    };
    file.write_all(&png_bytes)?;
    Ok(())
}

#[cfg(all(not(windows), not(feature = "rav1e")))]
pub fn encode_frame_to_ivf<P: AsRef<std::path::Path>>(_out_path: P, _frame_index: u64, _imgbuf: &image::ImageBuffer<image::Rgba<u8>, Vec<u8>>) -> Result<(), Box<dyn std::error::Error>> {
    Err("rav1e encoder not available in this build".into())
}

#[cfg(target_os = "windows")]
pub mod win_capture {
    use image::{ImageBuffer, Rgba};
    use std::thread;
    use std::time::Duration;
    use winapi::shared::windef::{HBITMAP, HDC, HWND};
    use winapi::um::wingdi::{BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, SelectObject, SRCCOPY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, RGBQUAD};
    use winapi::um::winuser::{GetDesktopWindow, GetDC, ReleaseDC, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    use winapi::ctypes::c_void;

    pub fn capture_loop<F: FnMut(ImageBuffer<Rgba<u8>, Vec<u8>>)> (mut callback: F) {
        unsafe {
            let hwnd: HWND = GetDesktopWindow();
            let hdc_screen: HDC = GetDC(hwnd);
            let width = GetSystemMetrics(SM_CXSCREEN);
            let height = GetSystemMetrics(SM_CYSCREEN);
            let hdc_mem: HDC = CreateCompatibleDC(hdc_screen);
            let hbm: HBITMAP = CreateCompatibleBitmap(hdc_screen, width, height);
            SelectObject(hdc_mem, hbm as _);

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }; 1],
            };
            let bufsize = (width * height * 4) as usize;
            let mut buf = vec![0u8; bufsize];

            loop {
                BitBlt(hdc_mem, 0, 0, width, height, hdc_screen, 0, 0, SRCCOPY);
                let ret = GetDIBits(
                    hdc_mem,
                    hbm,
                    0,
                    height as u32,
                    buf.as_mut_ptr() as *mut c_void,
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                if ret == 0 {
                    eprintln!("GetDIBits failed");
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
                // BGRA → RGBA
                for chunk in buf.chunks_exact_mut(4) {
                    chunk.swap(0, 2);
                }
                let img_buf = ImageBuffer::from_raw(width as u32, height as u32, buf.clone())
                    .expect("Failed to create ImageBuffer");
                callback(img_buf);
                thread::sleep(Duration::from_millis(33)); // ~30 FPS
            }
            // Cleanup (never reached in loop)
            DeleteObject(hbm as _);
            DeleteDC(hdc_mem);
            ReleaseDC(hwnd, hdc_screen);
        }
    }
}
