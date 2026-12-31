use crate::files;
use anyhow::{ensure, Context, Result};
use image::{codecs::jpeg::JpegEncoder, metadata::Orientation, DynamicImage, ImageReader, Limits};
use std::{
    fs::File,
    io::{BufReader, Read},
    path::{Path, PathBuf},
    time::Duration,
};

const EDGE: u32 = 192;
// Leave room for the base64 envelope on the inter-NAS JSON transport.
pub const MAX_BYTES: usize = 16 * 1024;
const DECODE_LIMIT: usize = 192 * 1024 * 1024;
static DECODERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

fn jpeg(reader: impl Read) -> Result<DynamicImage> {
    use jpeg_decoder::{Decoder, PixelFormat};
    let mut decoder = Decoder::new(reader);
    decoder.set_max_decoding_buffer_size(DECODE_LIMIT);
    decoder.read_info()?;
    let info = decoder.info().context("Missing JPEG dimensions")?;
    ensure!(
        u64::from(info.width) * u64::from(info.height) <= 100_000_000,
        "JPEG dimensions exceed preview limit"
    );
    // Use the JPEG decoder's reduced-resolution IDCT for large camera originals.
    let (w, h) = decoder.scale(EDGE as u16, EDGE as u16)?;
    let pixels = decoder.decode()?;
    let mut image = match info.pixel_format {
        PixelFormat::RGB24 => DynamicImage::ImageRgb8(
            image::RgbImage::from_raw(w.into(), h.into(), pixels).context("Invalid RGB preview")?,
        ),
        PixelFormat::L8 => DynamicImage::ImageLuma8(
            image::GrayImage::from_raw(w.into(), h.into(), pixels)
                .context("Invalid grayscale preview")?,
        ),
        _ => anyhow::bail!("Unsupported JPEG color format"),
    };
    if let Some(orientation) = decoder.exif_data().and_then(Orientation::from_exif_chunk) {
        image.apply_orientation(orientation);
    }
    Ok(image)
}

fn photo(file: File) -> Result<DynamicImage> {
    let mut reader = ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    if reader.format() == Some(image::ImageFormat::Jpeg) {
        return jpeg(reader.into_inner());
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(DECODE_LIMIT as u64);
    limits.max_image_width = Some(20000);
    limits.max_image_height = Some(20000);
    reader.limits(limits);
    Ok(reader.decode()?)
}

fn encode(image: DynamicImage) -> Result<Vec<u8>> {
    for (edge, quality) in [(EDGE, 68), (144, 58), (96, 50)] {
        let thumb = if image.width().max(image.height()) > edge {
            image.thumbnail(edge, edge).into_rgb8()
        } else {
            image.to_rgb8()
        };
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, quality).encode_image(&thumb)?;
        if bytes.len() <= MAX_BYTES {
            return Ok(bytes);
        }
    }
    anyhow::bail!("Thumbnail exceeds size limit")
}

async fn video(file: File, format: &str) -> Result<Vec<u8>> {
    let exe = [
        "/usr/bin/ffmpeg",
        "/var/packages/ffmpeg7/target/bin/ffmpeg",
        "/var/packages/ffmpeg6/target/bin/ffmpeg",
        "/var/packages/ffmpeg/target/bin/ffmpeg",
        "/opt/homebrew/bin/ffmpeg",
        "/usr/local/bin/ffmpeg",
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file())
    .context("No DSM video preview or local FFmpeg")?;
    let input = if cfg!(target_os = "linux") {
        "/proc/self/fd/0"
    } else {
        "/dev/fd/0"
    };
    // The input is the already-open file. Never pass a user-supplied path or URL to FFmpeg.
    let mut cmd = tokio::process::Command::new(exe);
    cmd.kill_on_drop(true).stdin(file).args([
        "-nostdin",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file",
        "-f",
        format,
        "-threads",
        "1",
        "-i",
        input,
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-vf",
        "scale=192:192:force_original_aspect_ratio=decrease",
        "-threads",
        "1",
        "-c:v",
        "mjpeg",
        "-f",
        "image2pipe",
        "pipe:1",
    ]);
    let result = tokio::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .context("Video preview timed out")??;
    ensure!(result.status.success(), "Video frame unavailable");
    encode(jpeg(&result.stdout[..])?)
}

pub async fn generate(root: PathBuf, path: String) -> Result<Vec<u8>> {
    let ext = Path::new(&path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let format = match ext.as_str() {
        "mp4" | "m4v" | "mov" => Some("mov"),
        "webm" | "mkv" => Some("matroska"),
        "avi" => Some("avi"),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "heic" | "avif" => None,
        _ => anyhow::bail!("Unsupported preview"),
    };
    enum Preview {
        Ready(Vec<u8>),
        Video(File, &'static str),
    }
    let permit = DECODERS.acquire().await?;
    let (preview, _permit) = tokio::task::spawn_blocking(move || -> Result<_> {
        let (original, cached) = files::preview_source(&root, &path)?;
        if let Some(file) = cached {
            match photo(file).and_then(encode) {
                Ok(data) => return Ok((Preview::Ready(data), permit)),
                Err(e) => tracing::debug!("Could not decode DSM thumbnail: {e:#}"),
            }
        }
        let preview = match format {
            Some(format) => Preview::Video(original, format),
            None => Preview::Ready(encode(photo(original)?)?),
        };
        Ok((preview, permit))
    })
    .await??;
    match preview {
        Preview::Ready(bytes) => Ok(bytes),
        Preview::Video(file, format) => video(file, format).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use std::fs;

    #[tokio::test]
    async fn large_photo_produces_a_complete_bounded_image() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let mut original = Vec::new();
        let image = RgbImage::from_fn(1200, 800, |_, y| {
            if y < 400 {
                Rgb([255, 0, 0])
            } else {
                Rgb([0, 0, 255])
            }
        });
        JpegEncoder::new(&mut original).encode_image(&image)?;
        // Valid JPEG comment segments push the image data beyond the old 8 MiB cutoff.
        let mut photo = File::create(root.join("camera.JPG"))?;
        use std::io::Write;
        photo.write_all(&original[..2])?;
        for _ in 0..135 {
            photo.write_all(&[0xff, 0xfe, 0xff, 0xff])?;
            photo.write_all(&[42; 65533])?;
        }
        photo.write_all(&original[2..])?;
        drop(photo);
        let data = generate(root.into(), "camera.JPG".into()).await?;
        assert!(data.len() <= MAX_BYTES && data.ends_with(&[0xff, 0xd9]));
        let thumb = image::load_from_memory(&data)?.into_rgb8();
        assert_eq!(thumb.dimensions(), (192, 128));
        assert!(thumb.get_pixel(40, 4)[0] > 220 && thumb.get_pixel(40, 120)[2] > 220);
        Ok(())
    }

    #[tokio::test]
    async fn reencodes_dsm_video_preview_and_rejects_unreadable_media() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::write(root.join("clip.mp4"), b"placeholder")?;
        let folder = root.join("@eaDir/clip.mp4");
        fs::create_dir_all(&folder)?;
        RgbImage::new(640, 360).save(folder.join("SYNOVIDEO_VIDEO_SCREENSHOT.jpg"))?;
        let data = generate(root.into(), "clip.mp4".into()).await?;
        assert_eq!(
            image::load_from_memory(&data)?.into_rgb8().dimensions(),
            (192, 108)
        );
        fs::write(root.join("broken.jpg"), b"not a picture")?;
        assert!(generate(root.into(), "broken.jpg".into()).await.is_err());
        assert!(generate(root.into(), "../outside.jpg".into())
            .await
            .is_err());
        Ok(())
    }
}
