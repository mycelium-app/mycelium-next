use rqrr::PreparedImage;

/// What the QR code of a computer holds: the code to join with and, on a line
/// of its own, the name of the computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scanned {
    pub code: String,
    pub computer: Option<String>,
}

impl Scanned {
    /// `text` is what a QR code or the clipboard has.
    pub fn from_text(text: &str) -> Self {
        let mut lines = text.trim().lines().map(str::trim);
        let code = lines.next().unwrap_or_default().to_owned();
        let computer = lines.next().filter(|name| !name.is_empty());

        Self {
            code,
            computer: computer.map(str::to_owned),
        }
    }
}

/// Looks for a QR code in a grey picture, of which each line takes `stride`
/// bytes. `None` if there is none that can be read, or the picture is too short.
pub fn scan(picture: &[u8], width: usize, height: usize, stride: usize) -> Option<Scanned> {
    let last_line = stride.checked_mul(height.checked_sub(1)?)?;
    if stride < width || picture.len() < last_line.checked_add(width)? {
        return None;
    }

    let mut prepared =
        PreparedImage::prepare_from_greyscale(width, height, |x, y| picture[y * stride + x]);
    let grids = prepared.detect_grids();
    let (_, text) = grids.iter().find_map(|grid| grid.decode().ok())?;

    Some(Scanned::from_text(&text))
}
