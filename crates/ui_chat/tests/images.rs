#![allow(clippy::unwrap_used)]

use gpui_kit::{
    ClipboardEntry, ClipboardItem, ClipboardString, Image, ImageFormat, TestAppContext,
};
use runtime_protocol::raw::RawJson;
use serde_json::{Value, json};
use ui_chat::images::{Message, Picture, pasted};

/// Two by one pixels: red, and half transparent blue.
fn bitmap(format: image::ImageFormat) -> Vec<u8> {
    let pixels = image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 128]).unwrap();
    let mut file = std::io::Cursor::new(Vec::new());
    pixels.write_to(&mut file, format).unwrap();
    file.into_inner()
}

fn png() -> Picture {
    let bytes = bitmap(image::ImageFormat::Png);
    Picture::new(Image::from_bytes(ImageFormat::Png, bytes))
}

fn clipboard(text: Option<&str>, images: usize) -> ClipboardItem {
    let text = text.map(|text| ClipboardEntry::String(ClipboardString::new(text.to_owned())));
    let image = ClipboardEntry::Image((*png().image()).clone());
    let images = std::iter::repeat_n(image, images);
    ClipboardItem {
        entries: text.into_iter().chain(images).collect(),
    }
}

#[test]
fn a_paste_takes_its_text_unless_that_only_names_the_image() {
    let cases = [
        (None, 1),
        (Some(""), 1),
        (Some("https://example.com/chart?size=2"), 1),
        (Some("file:///tmp/chart.png"), 1),
        (Some("My chart.PNG\n"), 1),
        (Some("The chart shows 12 sales"), 0),
        (Some("https://example.com is where it was"), 0),
        (Some("one.png\ntwo.png"), 0),
    ];
    for (text, images) in cases {
        assert_eq!(pasted(&clipboard(text, 1)).len(), images, "{text:?}");
    }

    assert_eq!(pasted(&clipboard(None, 2)).len(), 2);
    assert!(pasted(&clipboard(Some("https://example.com"), 0)).is_empty());
}

#[test]
fn images_go_before_the_text_and_come_back_the_same() {
    let message = Message {
        text: "What is this?".to_owned(),
        images: vec![png(), png()],
    };
    let blocks: Vec<Value> = message.content().read().unwrap();
    let kinds: Vec<_> = blocks.iter().map(|block| &block["type"]).collect();
    assert_eq!(kinds, ["image", "image", "text"]);
    assert_eq!(blocks[0]["mimeType"], "image/png");
    assert_eq!(Message::read(&message.content()), message);
}

#[test]
fn a_message_may_hold_only_images() {
    let message = Message {
        text: String::new(),
        images: vec![png()],
    };
    let blocks: Vec<Value> = message.content().read().unwrap();
    assert_eq!(blocks.len(), 1);
    assert!(!message.is_empty());
}

#[test]
fn an_image_that_cannot_be_read_is_named() {
    let content = json!([
        { "type": "image", "mimeType": "image/png", "data": "no base64" },
        { "type": "image", "mimeType": "image/unheard-of", "data": "" },
    ]);
    let message = Message::read(&RawJson::of(&content).unwrap());
    assert_eq!(message, Message::from("[image][image]"));
}

#[gpui_kit::test]
fn other_formats_become_png_with_the_same_pixels(cx: &mut TestAppContext) {
    let renderer = cx.update(|cx| cx.svg_renderer());
    let bytes = bitmap(image::ImageFormat::Tiff);
    let tiff = Picture::new(Image::from_bytes(ImageFormat::Tiff, bytes));
    let png = tiff.to_send(renderer.clone()).unwrap();
    assert_eq!(png.format(), ImageFormat::Png);
    let pixels = image::load_from_memory(&png.image().bytes).unwrap();
    assert_eq!(
        pixels.to_rgba8().into_raw(),
        [255, 0, 0, 255, 0, 0, 255, 128]
    );

    let broken = Picture::new(Image::from_bytes(ImageFormat::Bmp, vec![0; 9]));
    let problem = broken.to_send(renderer).unwrap_err();
    assert_eq!(problem, "can't be read. Remove it, and copy it again");
}

#[gpui_kit::test]
fn an_image_that_no_agent_takes_is_refused_before_it_is_sent(cx: &mut TestAppContext) {
    let renderer = cx.update(|cx| cx.svg_renderer());
    let mut wide = std::io::Cursor::new(Vec::new());
    let pixels = image::GrayImage::new(8001, 1);
    pixels.write_to(&mut wide, image::ImageFormat::Png).unwrap();
    let mut heavy = bitmap(image::ImageFormat::Png);
    heavy.resize(7_600_000, 0);
    for (bytes, reason) in [(wide.into_inner(), "8001 by 1"), (heavy, "7.5 MB")] {
        let picture = Picture::new(Image::from_bytes(ImageFormat::Png, bytes));
        let problem = picture.to_send(renderer.clone()).unwrap_err();
        assert!(problem.contains(reason), "{problem}");
    }
}

#[test]
fn a_chosen_file_is_read_by_what_it_holds() {
    let folder = tempfile::tempdir().unwrap();
    let file = |name: &str, bytes: &[u8]| {
        let path = folder.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };

    let misnamed = file("chart.jpg", &bitmap(image::ImageFormat::Png));
    assert_eq!(Picture::open(&misnamed).unwrap().format(), ImageFormat::Png);
    let bitmap = file("chart.bmp", &bitmap(image::ImageFormat::Bmp));
    assert_eq!(Picture::open(&bitmap).unwrap().format(), ImageFormat::Bmp);
    let drawing = file("chart.SVG", b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>");
    assert_eq!(Picture::open(&drawing).unwrap().format(), ImageFormat::Svg);

    let notes = Picture::open(&file("notes.txt", b"Three sales")).unwrap_err();
    assert!(notes.starts_with("notes.txt is not an image"), "{notes}");
    let missing = Picture::open(&folder.path().join("gone.png")).unwrap_err();
    assert!(missing.starts_with("gone.png can't be read"), "{missing}");
}
