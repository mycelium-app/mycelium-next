//! Messages that hold images as well as text, and what a paste puts in them.

use std::{fmt, fs, io::Cursor, path::Path, sync::Arc};

use agent_client_protocol::v2::schema::{ContentBlock, ImageContent};
use anyhow::{Context as _, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui_kit::{ClipboardEntry, ClipboardItem, Image, ImageFormat, SvgRenderer};
use image::{ExtendedColorType, ImageEncoder as _, ImageReader, codecs::png::PngEncoder};
use runtime_protocol::raw::RawJson;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use serde_json::{Value, json};

/// Of the content of one message as JSON, which Runtime refuses beyond this.
pub const LARGEST_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Of one image as base64, and in pixels. Claude Code refuses more.
const LARGEST_IMAGE_BYTES: usize = 10_000_000;
const LONGEST_SIDE: u32 = 8000;

/// Of a file that a person chooses. It can get smaller before it is sent.
const LARGEST_FILE_BYTES: u64 = 100 * 1024 * 1024;

const ENDINGS: [&str; 12] = [
    ".png", ".jpg", ".jpeg", ".jfif", ".gif", ".webp", ".bmp", ".tif", ".tiff", ".svg", ".ico",
    ".avif",
];

/// An image of a message. Copies share its bytes.
#[derive(Clone, PartialEq)]
pub struct Picture(Arc<Image>);

impl Picture {
    pub fn new(image: Image) -> Self {
        Self(Arc::new(image))
    }

    /// Reads a file, so it belongs on a thread that may wait. The error is for a
    /// person to read.
    pub fn open(path: &Path) -> Result<Self, String> {
        let name = path.file_name().unwrap_or(path.as_os_str());
        let name = name.to_string_lossy();
        let unreadable = |error: std::io::Error| format!("{name} can't be read: {error}");
        let size = fs::metadata(path).map_err(unreadable)?.len();
        if size > LARGEST_FILE_BYTES {
            return Err(format!(
                "{name} is larger than 100 MB. Choose a smaller image"
            ));
        }

        let bytes = fs::read(path).map_err(unreadable)?;
        let is_svg = name.to_lowercase().ends_with(".svg");
        let format = if is_svg {
            Some(ImageFormat::Svg)
        } else {
            let format = image::guess_format(&bytes).ok();
            format.and_then(|format| ImageFormat::from_mime_type(format.to_mime_type()))
        };
        let format = format.ok_or_else(|| {
            format!("{name} is not an image that agents take. Choose a PNG, JPEG, GIF or WebP file")
        })?;
        Ok(Self::new(Image::from_bytes(format, bytes)))
    }

    /// For drawing it.
    pub fn image(&self) -> Arc<Image> {
        self.0.clone()
    }

    pub fn format(&self) -> ImageFormat {
        self.0.format
    }

    fn to_png(&self, svg_renderer: SvgRenderer) -> anyhow::Result<Self> {
        let decoded = self.0.to_image_data(svg_renderer)?;
        let size = decoded.size(0);
        let pixels = decoded.as_bytes(0).context("it is empty")?;
        let mut pixels = pixels.to_vec();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }

        let (width, height) = (u32::from(size.width), u32::from(size.height));
        ensure!(width > 0 && height > 0, "it is empty");
        let mut png = Cursor::new(Vec::new());
        PngEncoder::new(&mut png).write_image(&pixels, width, height, ExtendedColorType::Rgba8)?;
        Ok(Self::new(Image::from_bytes(
            ImageFormat::Png,
            png.into_inner(),
        )))
    }

    /// The image as agents take it: a PNG if they do not know its format. It
    /// takes a while, so it belongs on a thread that may wait. The error
    /// completes "The image …".
    pub fn to_send(&self, svg_renderer: SvgRenderer) -> Result<Self, String> {
        let known = [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::Webp,
        ];
        let picture = if known.contains(&self.0.format) {
            Ok(self.clone())
        } else {
            self.to_png(svg_renderer)
        };
        let size = picture.and_then(|picture| Ok((picture.size()?, picture)));
        let Ok(((width, height), picture)) = size else {
            return Err("can't be read. Remove it, and copy it again".to_owned());
        };
        if width.max(height) > LONGEST_SIDE {
            return Err(format!(
                "is {width} by {height} pixels, and agents take {LONGEST_SIDE} at most. Remove it, or paste a smaller one"
            ));
        }

        if picture.sent_bytes() > LARGEST_IMAGE_BYTES {
            return Err(
                "is larger than 7.5 MB, which agents don't take. Remove it, or paste a smaller one"
                    .to_owned(),
            );
        }

        Ok(picture)
    }

    /// How much of a message it takes up, which holds it as base64.
    pub fn sent_bytes(&self) -> usize {
        self.0.bytes.len().div_ceil(3) * 4
    }

    /// In pixels.
    pub fn size(&self) -> anyhow::Result<(u32, u32)> {
        let file = ImageReader::new(Cursor::new(&self.0.bytes)).with_guessed_format()?;
        Ok(file.into_dimensions()?)
    }

    /// `None` if it is not an image this app can show.
    pub fn read(content: &ImageContent) -> Option<Self> {
        let format = ImageFormat::from_mime_type(content.mime_type.as_ref())?;
        let bytes = STANDARD.decode(&content.data).ok()?;
        Some(Self::new(Image::from_bytes(format, bytes)))
    }

    fn content(&self) -> Value {
        json!({
            "type": "image",
            "mimeType": self.0.format.mime_type(),
            "data": STANDARD.encode(&self.0.bytes),
        })
    }
}

impl fmt::Debug for Picture {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Image { format, bytes, .. } = &*self.0;
        write!(formatter, "Picture({format:?}, {} bytes)", bytes.len())
    }
}

impl Serialize for Picture {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.content().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Picture {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let content = ImageContent::deserialize(deserializer)?;
        Self::read(&content).ok_or_else(|| D::Error::custom("an image that cannot be read"))
    }
}

/// What a person sends at once, or an agent says.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Picture>,
}

impl Message {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.images.is_empty()
    }

    /// As ACP content, the images first.
    pub fn content(&self) -> RawJson {
        let images = self.images.iter().map(Picture::content);
        let text = (!self.text.is_empty()).then(|| json!({ "type": "text", "text": self.text }));
        let blocks: Vec<Value> = images.chain(text).collect();
        RawJson::of(&blocks).expect("a JSON value is always valid JSON")
    }

    /// From ACP content of any client.
    pub fn read(content: &RawJson) -> Self {
        let blocks: Vec<ContentBlock> = content.read().unwrap_or_default();
        Self::of(&blocks)
    }

    pub fn of(blocks: &[ContentBlock]) -> Self {
        let mut message = Self::default();
        for block in blocks {
            message.push(block);
        }

        message
    }

    pub fn push(&mut self, block: &ContentBlock) {
        match picture_in(block) {
            Some(picture) => self.images.push(picture),
            None => self.text.push_str(&text_of(block)),
        }
    }
}

impl From<&str> for Message {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            images: Vec::new(),
        }
    }
}

pub fn picture_in(block: &ContentBlock) -> Option<Picture> {
    match block {
        ContentBlock::Image(content) => Picture::read(content),
        _ => None,
    }
}

/// What stands for a block where only text can be shown.
pub fn text_of(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text(text) => text.text.clone(),
        ContentBlock::ResourceLink(link) => format!("[{}]({})", link.name, link.uri),
        ContentBlock::Image(_) => "[image]".to_owned(),
        ContentBlock::Audio(_) => "[audio]".to_owned(),
        _ => String::new(),
    }
}

/// The images a paste puts in the message. Empty if its text is pasted instead.
pub fn pasted(clipboard: &ClipboardItem) -> Vec<Picture> {
    let text = clipboard.text().unwrap_or_default();
    if !text.trim().is_empty() && !names_an_image(&text) {
        return Vec::new();
    }

    let entries = clipboard.entries.iter();
    let images = entries.filter_map(|entry| match entry {
        ClipboardEntry::Image(image) => Some(Picture::new(image.clone())),
        ClipboardEntry::String(_) | ClipboardEntry::ExternalPaths(_) => None,
    });
    images.collect()
}

/// Whether the text is only the address or the file name of an image.
fn names_an_image(text: &str) -> bool {
    let text = text.trim().to_lowercase();
    if text.contains('\n') {
        return false;
    }

    let mut schemes = ["http://", "https://", "file://", "data:image/"].iter();
    let is_address = schemes.any(|scheme| text.starts_with(scheme));
    let is_one_word = !text.contains(char::is_whitespace);
    is_address && is_one_word || ENDINGS.iter().any(|ending| text.ends_with(ending))
}
