use std::{
    io::{Cursor, Write},
    path::{Component, Path, PathBuf},
};

use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use laravel::config::{Config, Env};

struct StorageRoot(PathBuf);

pub fn configure(config: &mut Config, env: &Env) {
    let storage = env
        .get::<PathBuf>("LARAVEL_STORAGE_PATH")
        .unwrap_or_else(|| PathBuf::from("storage"));
    config.set(StorageRoot(storage.join("app/public")));
}

#[derive(Default)]
pub struct Files {
    root: Option<Dir>,
    created: Vec<String>,
    remove_on_commit: Vec<String>,
}

impl Files {
    fn root(&mut self) -> laravel::Result<&Dir> {
        if self.root.is_none() {
            let config = laravel::config();
            let path = &config.section::<StorageRoot>().0;
            std::fs::create_dir_all(path)?;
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
        ensure_relative(path)?;
        if let Some(parent) = Path::new(path).parent() {
            self.root()?.create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = self.root()?.open_with(path, &options)?;
        self.created.push(path.to_owned());
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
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

fn ensure_relative(path: &str) -> laravel::Result<()> {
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

pub struct ImageFiles {
    pub display: Vec<u8>,
    pub thumbnail: Vec<u8>,
}

pub fn prepare_item_image(
    bytes: Vec<u8>,
    display_format: ImageFormat,
) -> laravel::Result<ImageFiles> {
    let (mut image, source_format) = decode(&bytes)?;
    let display = if source_format == display_format {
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

fn decode(bytes: &[u8]) -> laravel::Result<(DynamicImage, ImageFormat)> {
    let format =
        image::guess_format(bytes).map_err(|_| laravel::abort_with(422, "上传文件必须是图片。"))?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return Err(laravel::abort_with(422, "不支持的图片格式。"));
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(10_000);
    limits.max_image_height = Some(10_000);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| laravel::abort_with(422, "图片格式或尺寸无效。"))?;
    let orientation = decoder
        .orientation()
        .map_err(|_| laravel::abort_with(422, "无法读取图片方向。"))?;
    let mut decoded = DynamicImage::from_decoder(decoder)
        .map_err(|_| laravel::abort_with(422, "无法解码图片。"))?;
    decoded.apply_orientation(orientation);
    Ok((decoded, format))
}

fn encode(image: &DynamicImage, format: ImageFormat) -> laravel::Result<Vec<u8>> {
    let mut output = Cursor::new(Vec::new());
    if format == ImageFormat::Jpeg {
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, 85)
            .encode_image(&DynamicImage::ImageRgb8(image.to_rgb8()))
            .map_err(laravel::Error::from)?;
    } else {
        image
            .write_to(&mut output, format)
            .map_err(laravel::Error::from)?;
    }
    Ok(output.into_inner())
}
