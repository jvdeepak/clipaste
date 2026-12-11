use super::wide;
use std::{io, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS,
    },
    UI::{
        Shell::{
            Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NOTIFYICONDATAW,
        },
        WindowsAndMessaging::{
            CreateIconIndirect, DestroyIcon, GetSystemMetrics, LoadIconW, HICON, ICONINFO,
            IDI_APPLICATION, SM_CXSMICON, SM_CYSMICON,
        },
    },
};

const BACKGROUND: u32 = 0xff19_1970;
const LETTER: u32 = 0xffff_ffff;
const CONNECTED: u32 = 0xff32_cd32;
const DISCONNECTED: u32 = 0xffff_8c00;

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub enum ClipboardKind {
    #[default]
    Empty,
    Text,
    Image,
}

impl ClipboardKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Empty => "Clipboard",
            Self::Text => "Text",
            Self::Image => "Image",
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Appearance {
    kind: ClipboardKind,
    connected: bool,
    width: usize,
    height: usize,
}

fn pixels(appearance: Appearance) -> Vec<u32> {
    (0..appearance.height)
        .flat_map(|row| {
            (0..appearance.width).map(move |column| {
                let x = ((column * 2 + 1) * 16 / appearance.width) as i32;
                let y = ((row * 2 + 1) * 16 / appearance.height) as i32;
                let dx = x - 25;
                let dy = y - 25;
                if dx * dx + dy * dy <= 25 {
                    return if appearance.connected {
                        CONNECTED
                    } else {
                        DISCONNECTED
                    };
                }
                let stem = (11..15).contains(&x) && (8..21).contains(&y);
                let glyph = match appearance.kind {
                    ClipboardKind::Image => stem,
                    ClipboardKind::Text => stem || (7..19).contains(&x) && (7..10).contains(&y),
                    ClipboardKind::Empty => {
                        (7..19).contains(&x)
                            && (7..21).contains(&y)
                            && (x < 11 || !(10..18).contains(&y))
                            && !(x == 7 && matches!(y, 7 | 20))
                    }
                };
                if glyph {
                    LETTER
                } else if (2..29).contains(&x) && (2..29).contains(&y) {
                    BACKGROUND
                } else {
                    0
                }
            })
        })
        .collect()
}

struct Icon(HICON);
impl Icon {
    fn new(appearance: Appearance) -> io::Result<Self> {
        let Appearance { width, height, .. } = appearance;
        let pixels = pixels(appearance);
        let stride = width.div_ceil(16) * 2;
        let mut mask = vec![0u8; stride * height];
        for (row, line) in pixels.chunks_exact(width).enumerate() {
            for (column, pixel) in line.iter().enumerate() {
                if pixel >> 24 == 0 {
                    mask[(height - 1 - row) * stride + column / 8] |= 0x80 >> (column % 8);
                }
            }
        }
        unsafe {
            let mut bitmap: BITMAPINFO = std::mem::zeroed();
            bitmap.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits = null_mut();
            let color = CreateDIBSection(
                null_mut(),
                &bitmap,
                DIB_RGB_COLORS,
                &mut bits,
                null_mut(),
                0,
            );
            if color.is_null() {
                return Err(io::Error::last_os_error());
            }
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast(), pixels.len());
            let monochrome = CreateBitmap(width as i32, height as i32, 1, 1, mask.as_ptr().cast());
            let result = if monochrome.is_null() {
                Err(io::Error::last_os_error())
            } else {
                let handle = CreateIconIndirect(&ICONINFO {
                    fIcon: 1,
                    xHotspot: 0,
                    yHotspot: 0,
                    hbmMask: monochrome,
                    hbmColor: color,
                });
                let result = if handle.is_null() {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(Self(handle))
                };
                DeleteObject(monochrome);
                result
            };
            DeleteObject(color);
            result
        }
    }
}
impl Drop for Icon {
    fn drop(&mut self) {
        unsafe {
            DestroyIcon(self.0);
        }
    }
}

pub struct Tray {
    window: HWND,
    callback: u32,
    registered: bool,
    label: String,
    icon: Option<(Appearance, Icon)>,
}

impl Tray {
    pub fn new(window: HWND, callback: u32) -> Self {
        Self {
            window,
            callback,
            registered: false,
            label: String::new(),
            icon: None,
        }
    }

    pub fn update(&mut self, kind: ClipboardKind, connected: bool, label: String) {
        let appearance = Appearance {
            kind,
            connected,
            width: unsafe { GetSystemMetrics(SM_CXSMICON).max(16) } as usize,
            height: unsafe { GetSystemMetrics(SM_CYSMICON).max(16) } as usize,
        };
        let changed = !self
            .icon
            .as_ref()
            .is_some_and(|(old, _)| *old == appearance);
        if !changed && self.registered && self.label == label {
            return;
        }
        let icon = changed.then(|| Icon::new(appearance).ok()).flatten();
        let mut data = self.data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = self.callback;
        data.hIcon = icon
            .as_ref()
            .or_else(|| self.icon.as_ref().map(|(_, icon)| icon))
            .map_or_else(
                || unsafe { LoadIconW(null_mut(), IDI_APPLICATION) },
                |icon| icon.0,
            );
        for (output, unit) in data.szTip.iter_mut().take(127).zip(wide(&label)) {
            *output = unit;
        }
        let action = if self.registered { NIM_MODIFY } else { NIM_ADD };
        self.registered = unsafe { Shell_NotifyIconW(action, &data) != 0 };
        if let Some(icon) = icon {
            self.icon = Some((appearance, icon));
        }
        self.label = label;
    }

    pub fn taskbar_created(&mut self) {
        self.registered = false;
    }

    fn data(&self) -> NOTIFYICONDATAW {
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.window;
        data.uID = 1;
        data
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if self.registered {
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &self.data());
            }
        }
    }
}

pub fn self_test() -> io::Result<()> {
    for size in [16, 32] {
        let mut icons = Vec::new();
        for kind in [
            ClipboardKind::Empty,
            ClipboardKind::Text,
            ClipboardKind::Image,
        ] {
            for connected in [false, true] {
                let appearance = Appearance {
                    kind,
                    connected,
                    width: size,
                    height: size,
                };
                let bitmap = pixels(appearance);
                assert!(
                    bitmap.contains(&0) && bitmap.contains(&BACKGROUND) && bitmap.contains(&LETTER)
                );
                assert!(bitmap.contains(&(if connected { CONNECTED } else { DISCONNECTED })));
                assert!(!icons.contains(&bitmap));
                icons.push(bitmap);
                Icon::new(appearance)?;
            }
        }
    }
    Ok(())
}
