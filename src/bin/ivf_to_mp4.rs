use std::env;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

fn read_u32_le<R: Read>(r: &mut R) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64_le<R: Read>(r: &mut R) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let in_path = args.next().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("out/out.ivf"));
    let out_path = args.next().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("out/out.mp4"));

    let mut f = File::open(&in_path)?;

    // Read IVF header (32 bytes)
    let mut header = [0u8; 32];
    f.read_exact(&mut header)?;
    if &header[0..4] != b"DKIF" {
        return Err("Not an IVF file".into());
    }

    // width/height at offsets 12/14 little endian
    let width = u16::from_le_bytes([header[12], header[13]]) as u32;
    let height = u16::from_le_bytes([header[14], header[15]]) as u32;

    // Simple approach: copy payloads into an MP4 using `mp4` crate.
    // We'll open an mp4 writer and add a video track for AV1.

    #[cfg(feature = "mp4")]
    {
        use mp4::{Mp4Writer, Mp4Config, TrackConfig, MediaConfig, VideoConfig};
        let out_file = File::create(&out_path)?;

        // Start writer
        let mp4_cfg = Mp4Config::default();
        let mut writer = Mp4Writer::write_start(out_file, &mp4_cfg)?;

        let track_cfg = TrackConfig {
            language: String::from("und"),
            media_conf: MediaConfig::Video(VideoConfig {
                width: width as u16,
                height: height as u16,
                timescale: 30,
                ..Default::default()
            }),
        };

        let track_id = writer.add_track(&track_cfg)?;

        // Read packets
        loop {
            // read frame size
            let sz = match read_u32_le(&mut f) {
                Ok(v) => v as usize,
                Err(_) => break,
            };
            let _pts = read_u64_le(&mut f)?;
            let mut data = vec![0u8; sz];
            f.read_exact(&mut data)?;

            // write sample (is_sync = true, duration = 1)
            writer.write_sample(track_id, &data, true, 1)?;
        }

        writer.finish()?;
    }

    #[cfg(not(feature = "mp4"))]
    {
        eprintln!("mp4 feature not enabled; build with --features mp4 to enable muxing");
    }

    Ok(())
}
