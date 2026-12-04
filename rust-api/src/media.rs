use std::{
    borrow::Cow,
    io::{Cursor, Write},
    path::{Component, Path, PathBuf},
};

use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use image::{
    AnimationDecoder, DynamicImage, Frame, ImageBuffer, ImageDecoder, ImageFormat, ImageReader,
    Limits,
};
use laravel::config::{Config, Env};

struct StorageRoot(PathBuf);

pub fn configure(config: &mut Config, env: &Env) {
    let storage = env
        .get::<PathBuf>("LARAVEL_STORAGE_PATH")
        .unwrap_or_else(|| PathBuf::from("storage"));
    config.set(StorageRoot(storage.join("app")));
}

#[derive(Clone, Copy, Default)]
pub enum Disk {
    #[default]
    Public,
    Cloud,
}

impl Disk {
    pub fn path(self) -> PathBuf {
        let config = laravel::config();
        config.section::<StorageRoot>().0.join(match self {
            Self::Public => "public",
            Self::Cloud => "cloud",
        })
    }
}

#[derive(Default)]
pub struct Files {
    disk: Disk,
    root: Option<Dir>,
    created: Vec<String>,
    remove_on_commit: Vec<String>,
}

impl Files {
    pub fn local(disk: Disk) -> Self {
        Self {
            disk,
            root: None,
            created: Vec::new(),
            remove_on_commit: Vec::new(),
        }
    }

    fn root(&mut self) -> laravel::Result<&Dir> {
        if self.root.is_none() {
            let path = self.disk.path();
            std::fs::create_dir_all(&path)?;
            self.root = Some(Dir::open_ambient_dir(path, ambient_authority())?);
        }
        Ok(self.root.as_ref().expect("图片存储目录已打开"))
    }

    pub fn read(&mut self, path: &str) -> laravel::Result<Option<Vec<u8>>> {
        ensure_relative(path)?;
        match self.root()?.read(path) {
            Ok(data) => Ok(Some(data)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn create(&mut self, path: &str, data: &[u8]) -> laravel::Result<()> {
        self.create_from(path, Cursor::new(data))
    }

    pub fn create_from(
        &mut self,
        path: &str,
        mut reader: impl std::io::Read,
    ) -> laravel::Result<()> {
        ensure_relative(path)?;
        if let Some(parent) = Path::new(path).parent() {
            self.root()?.create_dir_all(parent)?;
        }
        // 完整写入以后才发布，避免客户端看到半张图；不覆盖已存在的文件。
        let temporary = format!("{path}.{}.part", laravel::str::random(16));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = self.root()?.open_with(&temporary, &options)?;
        self.created.push(temporary.clone());
        std::io::copy(&mut reader, &mut file)?;
        file.flush()?;
        file.sync_all()?;
        let root = self.root()?;
        root.hard_link(&temporary, root, path)?;
        self.created.push(path.to_owned());
        self.root()?.remove_file(temporary)?;
        Ok(())
    }

    pub fn exists(&mut self, path: &str) -> laravel::Result<bool> {
        ensure_relative(path)?;
        Ok(self.root()?.try_exists(path)?)
    }

    pub fn delete_after_commit(&mut self, path: &str) -> laravel::Result<()> {
        ensure_relative(path)?;
        self.root()?;
        self.remove_on_commit.push(path.to_owned());
        Ok(())
    }

    pub fn commit(mut self) {
        self.created.clear();
        if let Some(root) = self.root.as_ref() {
            for path in &self.remove_on_commit {
                remove_file(root, path);
            }
        }
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        if let Some(root) = self.root.as_ref() {
            for path in &self.created {
                remove_file(root, path);
            }
        }
    }
}

fn remove_file(root: &Dir, path: &str) {
    if let Err(error) = root.remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path, %error, "清理物品图片失败");
    }
}

pub(crate) fn ensure_relative(path: &str) -> laravel::Result<()> {
    if path.is_empty()
        || path.contains('\\')
        || Path::new(path)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(laravel::Error::msg("无效图片储存路径"));
    }
    Ok(())
}

pub fn filename_under(path: &str, prefix: &str) -> Option<String> {
    let name = path.strip_prefix(prefix)?;
    if name.is_empty() || name.contains(['/', '\\']) || matches!(name, "." | "..") {
        return None;
    }
    Some(name.to_owned())
}

pub fn companion(path: &str, suffix: &str) -> Option<String> {
    let (base, extension) = path.rsplit_once('.')?;
    Some(format!("{base}{suffix}.{extension}"))
}

pub fn format(extension: &str) -> Option<ImageFormat> {
    match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "png" => Some(ImageFormat::Png),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Picture {
    Standard(ImageFormat),
    Heif,
}

impl Picture {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Standard(ImageFormat::Png) => "png",
            Self::Standard(ImageFormat::Gif) => "gif",
            Self::Standard(ImageFormat::WebP) => "webp",
            Self::Heif => "heic",
            Self::Standard(_) => "jpg",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Standard(ImageFormat::Png) => "image/png",
            Self::Standard(ImageFormat::Gif) => "image/gif",
            Self::Standard(ImageFormat::WebP) => "image/webp",
            Self::Heif => "image/heic",
            Self::Standard(_) => "image/jpeg",
        }
    }
}

pub fn detect(bytes: &[u8]) -> laravel::Result<Picture> {
    if bytes.len() >= 20
        && &bytes[4..8] == b"ftyp"
        && matches!(
            &bytes[8..12],
            b"heic"
                | b"heix"
                | b"hevc"
                | b"hevx"
                | b"heif"
                | b"heis"
                | b"heim"
                | b"hevm"
                | b"mif1"
                | b"msf1"
        )
    {
        return Ok(Picture::Heif);
    }
    match image::guess_format(bytes) {
        Ok(
            format @ (ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP),
        ) => Ok(Picture::Standard(format)),
        _ => Err(laravel::abort_with(422, "上传文件必须是图片。")),
    }
}

pub struct ImageFiles {
    pub display: Vec<u8>,
    pub thumbnail: Vec<u8>,
}

pub fn prepare_item_image(
    bytes: Vec<u8>,
    display_format: ImageFormat,
) -> laravel::Result<ImageFiles> {
    let (mut image, source_format) = decode(&bytes)?;
    let display = if source_format == Picture::Standard(display_format) {
        bytes
    } else {
        encode(&image, display_format)?
    };
    if image.width() > 200 || image.height() > 200 {
        image = image.resize_to_fill(200, 200, image::imageops::FilterType::Lanczos3);
    }
    Ok(ImageFiles {
        display,
        thumbnail: encode(&image, display_format)?,
    })
}

pub fn prepare_upload(bytes: Vec<u8>, output: ImageFormat) -> laravel::Result<ImageFiles> {
    if output == ImageFormat::Gif && detect(&bytes)? == Picture::Standard(ImageFormat::Gif) {
        return resize_gif(bytes);
    }
    let (image, _) = decode(&bytes)?;
    let display = if output == ImageFormat::WebP && animated_webp(&bytes)? {
        bytes
    } else {
        encode_with_quality(&fit(&image, 800), output, 85)?
    };
    Ok(ImageFiles {
        display,
        thumbnail: encode_with_quality(&fit(&image, 200), output, 80)?,
    })
}

pub fn prepare_cutout(bytes: Vec<u8>) -> laravel::Result<ImageFiles> {
    if detect(&bytes)? != Picture::Standard(ImageFormat::Png) {
        return Err(laravel::Error::msg("去背景服务返回的内容不是 PNG"));
    }
    let (image, _) = decode(&bytes)?;
    Ok(ImageFiles {
        display: bytes,
        thumbnail: encode(&fit(&image, 200), ImageFormat::Png)?,
    })
}

fn fit(image: &DynamicImage, edge: u32) -> Cow<'_, DynamicImage> {
    if image.width() > edge || image.height() > edge {
        Cow::Owned(image.resize(edge, edge, image::imageops::FilterType::Lanczos3))
    } else {
        Cow::Borrowed(image)
    }
}

fn animated_webp(bytes: &[u8]) -> laravel::Result<bool> {
    use image::codecs::webp::WebPDecoder;
    if detect(bytes)? != Picture::Standard(ImageFormat::WebP) {
        return Ok(false);
    }
    Ok(WebPDecoder::new(Cursor::new(bytes))?.has_animation())
}

fn resize_gif(bytes: Vec<u8>) -> laravel::Result<ImageFiles> {
    use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
    use image::metadata::LoopCount;
    let mut decoder = GifDecoder::new(Cursor::new(bytes))?;
    decoder.set_limits(limits())?;
    let repeat = match decoder.loop_count() {
        LoopCount::Infinite => Some(Repeat::Infinite),
        LoopCount::Finite(count) => u16::try_from(count.get().saturating_sub(1))
            .ok()
            .filter(|count| *count > 0)
            .map(Repeat::Finite),
    };
    let mut display = Vec::new();
    let mut thumbnail = Vec::new();
    {
        let mut large = GifEncoder::new(&mut display);
        let mut small = GifEncoder::new(&mut thumbnail);
        if let Some(repeat) = repeat {
            large.set_repeat(repeat)?;
            small.set_repeat(repeat)?;
        }
        for frame in decoder.into_frames() {
            let frame = frame?;
            let delay = frame.delay();
            let image = DynamicImage::ImageRgba8(frame.into_buffer());
            let full = fit(&image, 800).into_owned().into_rgba8();
            let thumb = fit(&image, 200).into_owned().into_rgba8();
            large.encode_frame(Frame::from_parts(full, 0, 0, delay))?;
            small.encode_frame(Frame::from_parts(thumb, 0, 0, delay))?;
        }
    }
    if display.is_empty() {
        return Err(laravel::abort_with(422, "GIF 图片没有可用帧。"));
    }
    Ok(ImageFiles { display, thumbnail })
}

fn decode(bytes: &[u8]) -> laravel::Result<(DynamicImage, Picture)> {
    let Picture::Standard(format) = detect(bytes)? else {
        return Ok((decode_heif(bytes)?, Picture::Heif));
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits());
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| laravel::abort_with(422, "图片格式或尺寸无效。"))?;
    let orientation = decoder
        .orientation()
        .map_err(|_| laravel::abort_with(422, "无法读取图片方向。"))?;
    let mut decoded = DynamicImage::from_decoder(decoder)
        .map_err(|_| laravel::abort_with(422, "无法解码图片。"))?;
    decoded.apply_orientation(orientation);
    Ok((decoded, Picture::Standard(format)))
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(10_000);
    limits.max_image_height = Some(10_000);
    limits
}

fn decode_heif(bytes: &[u8]) -> laravel::Result<DynamicImage> {
    use heif_dl::Samples;
    let raw = heif_dl::decode(bytes, 100_000_000).map_err(|error| {
        tracing::warn!(%error, "HEIC 解码失败");
        laravel::abort_with(422, "无法解码 HEIC 图片。")
    })?;
    limits().check_dimensions(raw.width, raw.height)?;
    let samples = match raw.samples {
        Samples::U8(samples) => samples,
        Samples::U16(samples) => samples
            .into_iter()
            .map(|value| (value >> 8) as u8)
            .collect(),
    };
    let mut samples = samples;
    if raw.premultiplied && matches!(raw.channels, 2 | 4) {
        let colors = raw.channels as usize - 1;
        for pixel in samples.chunks_exact_mut(raw.channels as usize) {
            let alpha = u16::from(pixel[colors]);
            for channel in &mut pixel[..colors] {
                *channel = (u16::from(*channel) * 255)
                    .checked_div(alpha)
                    .unwrap_or(0)
                    .min(255) as u8;
            }
        }
    }
    let (w, h) = (raw.width, raw.height);
    let image = match raw.channels {
        1 => ImageBuffer::from_raw(w, h, samples).map(DynamicImage::ImageLuma8),
        2 => ImageBuffer::from_raw(w, h, samples).map(DynamicImage::ImageLumaA8),
        3 => ImageBuffer::from_raw(w, h, samples).map(DynamicImage::ImageRgb8),
        4 => ImageBuffer::from_raw(w, h, samples).map(DynamicImage::ImageRgba8),
        _ => None,
    };
    image.ok_or_else(|| laravel::abort_with(422, "HEIC 像素格式无效。"))
}

fn encode(image: &DynamicImage, format: ImageFormat) -> laravel::Result<Vec<u8>> {
    encode_with_quality(image, format, 85)
}

fn encode_with_quality(
    image: &DynamicImage,
    format: ImageFormat,
    quality: u8,
) -> laravel::Result<Vec<u8>> {
    let mut output = Cursor::new(Vec::new());
    if format == ImageFormat::Jpeg {
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, quality)
            .encode_image(&DynamicImage::ImageRgb8(image.to_rgb8()))
            .map_err(laravel::Error::from)?;
    } else {
        image
            .write_to(&mut output, format)
            .map_err(laravel::Error::from)?;
    }
    Ok(output.into_inner())
}
