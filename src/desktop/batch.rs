use super::{bridge::ARCHIVE, config, wide};
use image::{DynamicImage, ImageFormat, RgbaImage};
use std::{
    fs,
    io::{self, Cursor, Write},
    path::{Path, PathBuf},
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HWND,
    System::{
        DataExchange::*,
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    },
};
use zip::{write::SimpleFileOptions, ZipWriter};

#[path = "../windows_dib.rs"]
mod windows_dib;

const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_PNG: usize = 32 * 1024 * 1024;
const MAX_COLLECTED_BYTES: usize = 160 * 1024 * 1024;
const SINGLE_GUARD: &str = "single-clipboard.batch";

pub enum Preview {
    Empty,
    Text(String),
    Image(DynamicImage),
}

struct Clipboard;
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
fn open(owner: HWND) -> io::Result<Clipboard> {
    if unsafe { OpenClipboard(owner) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(Clipboard)
    }
}

fn blob(format: u32, limit: usize) -> Option<Vec<u8>> {
    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle);
        if size == 0 || size > limit {
            return None;
        }
        let data = GlobalLock(handle).cast::<u8>();
        if data.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(data, size).to_vec();
        GlobalUnlock(handle);
        Some(bytes)
    }
}

pub fn read() -> io::Result<Preview> {
    let _clipboard = open(null_mut())?;
    let png = unsafe { RegisterClipboardFormatW(wide("PNG").as_ptr()) };
    let image = blob(png, MAX_PNG)
        .and_then(|bytes| image::load_from_memory_with_format(&bytes, ImageFormat::Png).ok())
        .or_else(|| blob(8, 400 * 1024 * 1024).and_then(|bytes| windows_dib::decode(&bytes)));
    if let Some(image) = image {
        return Ok(Preview::Image(image));
    }
    if unsafe { IsClipboardFormatAvailable(8) } != 0 {
        return Err(io::Error::other(
            "The clipboard image could not be read yet.",
        ));
    }
    const CF_UNICODETEXT: u32 = 13;
    if let Some(bytes) = blob(CF_UNICODETEXT, 64 * 1024 * 1024) {
        let mut text: Vec<_> = bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .take_while(|unit| *unit != 0)
            .take(8001)
            .collect();
        let truncated = text.len() > 8000;
        text.truncate(8000);
        let mut display = String::from_utf16_lossy(&text);
        if truncated {
            display.push_str("\r\n[Preview limited to 8,000 characters]");
        }
        if !display.is_empty() {
            return Ok(Preview::Text(display));
        }
    }
    Ok(Preview::Empty)
}

pub fn clear_clipboard(owner: HWND) -> io::Result<()> {
    let _clipboard = open(owner)?;
    if unsafe { EmptyClipboard() } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub struct Shot {
    pub checked: bool,
    pub preview: RgbaImage,
    png: Vec<u8>,
}
impl Shot {
    fn bytes(&self) -> usize {
        // Include the thumbnail buffer and room for ZIP metadata for this entry.
        self.png.len() + self.preview.as_raw().len() + 160
    }
}

pub struct Batch {
    pub shots: Vec<Shot>,
    pub collecting: bool,
    expires: Option<Instant>,
    sequence: u32,
    start_sequence: u32,
    start_guarded: bool,
    path: PathBuf,
    guard: PathBuf,
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

impl Batch {
    pub fn new(root: &Path) -> io::Result<Self> {
        let path = root.join(ARCHIVE);
        let guard = root.join(SINGLE_GUARD);
        remove(&path)?;
        remove(&guard)?;
        Ok(Self {
            shots: Vec::new(),
            collecting: false,
            expires: None,
            sequence: 0,
            start_sequence: 0,
            start_guarded: false,
            path,
            guard,
        })
    }

    pub fn start(&mut self, sequence: u32) -> io::Result<()> {
        let guarded = fs::read_to_string(&self.guard)
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            == Some(sequence);
        config::atomic(&self.guard, |file| file.write_all(b"collecting"))?;
        self.start_sequence = sequence;
        self.start_guarded = guarded;
        if let Err(error) = remove(&self.path) {
            self.unpause_if_unchanged(sequence)?;
            return Err(error);
        }
        self.shots.clear();
        self.collecting = true;
        self.expires = Some(Instant::now() + RETENTION);
        self.sequence = sequence;
        Ok(())
    }

    pub fn capture(&mut self, preview: &Preview, sequence: u32) -> io::Result<bool> {
        if !self.collecting || self.sequence == sequence {
            return Ok(false);
        }
        self.sequence = sequence;
        let Preview::Image(image) = preview else {
            return Ok(false);
        };
        if u64::from(image.width()) * u64::from(image.height()) > 100_000_000 {
            return Err(io::Error::other("Image is larger than 100 megapixels."));
        }
        let mut png = Cursor::new(Vec::new());
        image
            .write_to(&mut png, ImageFormat::Png)
            .map_err(io::Error::other)?;
        let png = png.into_inner();
        if png.len() > MAX_PNG {
            return Err(io::Error::other("Image is larger than 32 MiB."));
        }
        let shot = Shot {
            checked: true,
            preview: image.thumbnail(116, 84).to_rgba8(),
            png,
        };
        if self.shots.iter().map(Shot::bytes).sum::<usize>() + shot.bytes() > MAX_COLLECTED_BYTES {
            return Err(io::Error::other(
                "The batch has reached its size limit. Remove an image to make room.",
            ));
        }
        self.shots.push(shot);
        Ok(true)
    }

    fn unpause_if_unchanged(&self, sequence: u32) -> io::Result<()> {
        if sequence == self.start_sequence && !self.start_guarded {
            remove(&self.guard)
        } else {
            config::atomic(&self.guard, |file| write!(file, "{sequence}"))
        }
    }

    pub fn finish(&mut self, sequence: u32) -> io::Result<()> {
        if !self.collecting || self.selected() == 0 {
            return Ok(());
        }
        config::atomic(&self.path, |file| {
            let mut archive = ZipWriter::new(file);
            for (index, shot) in self.shots.iter().filter(|shot| shot.checked).enumerate() {
                archive.start_file(
                    format!("{}.png", index + 1),
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )?;
                archive.write_all(&shot.png)?;
            }
            archive.finish()?;
            Ok(())
        })?;
        if let Err(error) = self.unpause_if_unchanged(sequence) {
            let _ = remove(&self.path);
            return Err(error);
        }
        self.shots.retain(|shot| shot.checked);
        self.collecting = false;
        self.expires = Some(Instant::now() + RETENTION);
        Ok(())
    }

    pub fn clear(&mut self, sequence: u32) -> io::Result<()> {
        if self.collecting {
            self.unpause_if_unchanged(sequence)?;
        }
        remove(&self.path)?;
        self.shots.clear();
        self.collecting = false;
        self.expires = None;
        Ok(())
    }

    pub fn expired(&self) -> bool {
        self.expires.is_some_and(|expiry| Instant::now() >= expiry)
    }

    pub fn selected(&self) -> usize {
        self.shots.iter().filter(|shot| shot.checked).count()
    }
}

pub fn self_test(root: &Path) -> io::Result<()> {
    let mut batch = Batch::new(root)?;
    batch.start(10)?;
    assert_eq!(fs::read_to_string(&batch.guard)?, "collecting");
    let image = Preview::Image(DynamicImage::new_rgba8(2, 2));
    for sequence in 11..=16 {
        batch.capture(&image, sequence)?;
    }
    assert_eq!(batch.shots.len(), 6);
    batch.shots[1].checked = false;
    batch.finish(16)?;
    assert_eq!(fs::read_to_string(&batch.guard)?, "16");
    let archive = zip::ZipArchive::new(fs::File::open(&batch.path)?)?;
    assert_eq!(archive.len(), 5);
    drop(archive);
    batch.clear(16)?;
    assert!(!batch.path.exists());
    assert_eq!(fs::read_to_string(&batch.guard)?, "16");
    Ok(())
}
