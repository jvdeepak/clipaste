use super::config;
use serde::{Deserialize, Serialize};
use std::{cell::Cell, fmt, io, path::Path, ptr::null_mut, sync::mpsc, thread};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub const ACTIVATED: u32 = WM_APP + 4;
pub const RECORDED: u32 = WM_APP + 5;
const HOTKEY_ID: i32 = 1;
const NUMPAD_DELETE: u16 = 0x100;
const MODIFIERS: u32 = MOD_CONTROL | MOD_ALT | MOD_SHIFT;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Binding {
    key: u16,
    modifiers: u32,
}

impl Default for Binding {
    fn default() -> Self {
        Self {
            key: VK_F12,
            modifiers: 0,
        }
    }
}

impl Binding {
    pub const OFF: Self = Self {
        key: 0,
        modifiers: 0,
    };

    fn valid(self) -> bool {
        let modified = self.modifiers & (MOD_CONTROL | MOD_ALT) != 0;
        self.modifiers & !MODIFIERS == 0
            && (self == Self::OFF
                || (VK_F1..=VK_F24).contains(&self.key)
                || self.key == NUMPAD_DELETE && modified
                || self.key == VK_DELETE && modified
                || modified
                    && ((0x41..=0x5a).contains(&self.key) || (0x30..=0x39).contains(&self.key)))
    }

    pub fn load(root: &Path) -> (Self, Option<String>) {
        match config::read::<Self>(&root.join("batch-shortcut.json")) {
            Ok(binding) if binding.valid() => (binding, None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (Self::default(), None),
            _ => (
                Self::OFF,
                Some("Invalid shortcut setting. Record a new shortcut to enable it.".into()),
            ),
        }
    }

    pub fn save(self, root: &Path) -> io::Result<()> {
        config::write(&root.join("batch-shortcut.json"), &self)
    }

    pub fn recorded(key: u16, flags: LPARAM) -> Result<Option<Self>, &'static str> {
        if matches!(key, VK_CONTROL | VK_MENU | VK_SHIFT | VK_LWIN | VK_RWIN) {
            return Ok(None);
        }
        let scan = ((flags as usize >> 16) & 0xff) as u32;
        let extended = flags as usize & (1 << 24) != 0;
        let modifiers = read_modifiers(|key| unsafe { GetKeyState(key as i32) < 0 });
        let win = unsafe { GetKeyState(VK_LWIN as i32) < 0 || GetKeyState(VK_RWIN as i32) < 0 };
        Self::from_press(key, scan, extended, modifiers, win).map(Some)
    }

    pub fn captured(key: u16, flags: LPARAM) -> Result<Self, &'static str> {
        let flags = flags as u32;
        Self::from_press(
            key,
            flags & 0xff,
            flags & (1 << 8) != 0,
            (flags >> 9) & MODIFIERS,
            flags & (1 << 14) != 0,
        )
    }

    fn from_press(
        key: u16,
        scan: u32,
        extended: bool,
        modifiers: u32,
        win: bool,
    ) -> Result<Self, &'static str> {
        if key == VK_BROWSER_SEARCH || key == 0x53 && win {
            return Err("This key sent Search. Try Fn+F12 or record another combination.");
        }
        if win {
            return Err("Choose a shortcut without the Windows key.");
        }
        let key = physical_key(key, scan, extended);
        let binding = Self { key, modifiers };
        if binding.valid() && key != 0 {
            Ok(binding)
        } else {
            Err("Press a function key, or use Ctrl or Alt with a letter, number, or Delete.")
        }
    }

    fn special(self) -> bool {
        matches!(self.key, VK_F12 | VK_DELETE | NUMPAD_DELETE)
    }
}

fn physical_key(key: u16, scan: u32, extended: bool) -> u16 {
    if key == VK_DECIMAL || !extended && (scan == 0x53 || key == VK_DELETE) {
        NUMPAD_DELETE
    } else {
        key
    }
}

fn read_modifiers(mut down: impl FnMut(u16) -> bool) -> u32 {
    [
        (VK_CONTROL, MOD_CONTROL),
        (VK_MENU, MOD_ALT),
        (VK_SHIFT, MOD_SHIFT),
    ]
    .into_iter()
    .filter_map(|(key, flag)| down(key).then_some(flag))
    .fold(0, |flags, flag| flags | flag)
}

impl fmt::Display for Binding {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == Self::OFF {
            return out.write_str("Off");
        }
        for (flag, label) in [
            (MOD_CONTROL, "Ctrl+"),
            (MOD_ALT, "Alt+"),
            (MOD_SHIFT, "Shift+"),
        ] {
            if self.modifiers & flag != 0 {
                out.write_str(label)?;
            }
        }
        match self.key {
            NUMPAD_DELETE => out.write_str("NumPad Delete"),
            VK_DELETE => out.write_str("Delete"),
            key @ VK_F1..=VK_F24 => write!(out, "F{}", key - VK_F1 + 1),
            key => write!(out, "{}", char::from_u32(u32::from(key)).unwrap_or('?')),
        }
    }
}

pub enum Hotkey {
    Off,
    Registered(HWND),
    Physical {
        thread_id: u32,
        worker: Option<thread::JoinHandle<()>>,
    },
}

impl Hotkey {
    pub fn register(window: HWND, binding: Binding) -> io::Result<Self> {
        if binding == Binding::OFF {
            return Ok(Self::Off);
        }
        if binding.special() {
            Self::physical(window, Some(binding))
        } else if unsafe {
            RegisterHotKey(
                window,
                HOTKEY_ID,
                binding.modifiers | MOD_NOREPEAT,
                u32::from(binding.key),
            )
        } != 0
        {
            Ok(Self::Registered(window))
        } else {
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Windows could not register this shortcut. Choose a different combination.",
            ))
        }
    }

    pub fn recorder(window: HWND) -> io::Result<Self> {
        Self::physical(window, None)
    }

    fn physical(window: HWND, binding: Option<Binding>) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let owner = window as usize;
        let worker = thread::Builder::new()
            .name("Clipaste physical shortcut".into())
            .spawn(move || physical_loop(binding, owner, sender))?;
        let registration = receiver.recv().map_err(io::Error::other)?;
        match registration {
            Ok(thread_id) => Ok(Self::Physical {
                thread_id,
                worker: Some(worker),
            }),
            Err(error) => {
                let _ = worker.join();
                Err(error)
            }
        }
    }

    pub fn accepts(&self, message: u32, id: WPARAM) -> bool {
        (message == WM_HOTKEY && id == HOTKEY_ID as usize && matches!(self, Self::Registered(_)))
            || (message == ACTIVATED && matches!(self, Self::Physical { .. }))
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        match self {
            Self::Off => (),
            Self::Registered(window) => unsafe {
                UnregisterHotKey(*window, HOTKEY_ID);
            },
            Self::Physical { thread_id, worker } => {
                unsafe {
                    PostThreadMessageW(*thread_id, WM_QUIT, 0, 0);
                }
                if let Some(worker) = worker.take() {
                    let _ = worker.join();
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct HookState {
    binding: Option<Binding>,
    owner: usize,
    down: bool,
    consumed: bool,
    held: u8,
}
thread_local! { static HOOK: Cell<Option<HookState>> = const { Cell::new(None) }; }
const MODIFIER_KEYS: [u16; 8] = [
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LMENU,
    VK_RMENU,
    VK_LSHIFT,
    VK_RSHIFT,
    VK_LWIN,
    VK_RWIN,
];

fn modifier_index(key: u16, scan: u32, extended: bool) -> Option<usize> {
    match key {
        VK_CONTROL => Some(usize::from(extended)),
        VK_MENU => Some(2 + usize::from(extended)),
        VK_SHIFT => Some(4 + usize::from(scan == 0x36)),
        key => MODIFIER_KEYS.iter().position(|candidate| *candidate == key),
    }
}

fn held_modifiers(held: u8) -> u32 {
    [
        (0b11, MOD_CONTROL),
        (0b1100, MOD_ALT),
        (0b110000, MOD_SHIFT),
    ]
    .into_iter()
    .filter(|(mask, _)| held & mask != 0)
    .map(|(_, modifier)| modifier)
    .fold(0, |a, b| a | b)
}

fn physical_loop(
    binding: Option<Binding>,
    owner: usize,
    sender: mpsc::SyncSender<io::Result<u32>>,
) {
    // F12 is reserved by RegisterHotKey, and RegisterHotKey cannot distinguish
    // the keypad's physical Delete key. Keep that matching on a message thread.
    HOOK.set(Some(HookState {
        binding,
        owner,
        down: false,
        consumed: false,
        held: MODIFIER_KEYS
            .into_iter()
            .enumerate()
            .fold(0, |mask, (i, vk)| {
                mask | (u8::from(unsafe { GetAsyncKeyState(vk as i32) < 0 }) << i)
            }),
    }));
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
        let hook = SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard),
            GetModuleHandleW(std::ptr::null()),
            0,
        );
        if hook.is_null() {
            let _ = sender.send(Err(io::Error::last_os_error()));
            return;
        }
        if sender.send(Ok(GetCurrentThreadId())).is_ok() {
            while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                DispatchMessageW(&message);
            }
        }
        UnhookWindowsHookEx(hook);
    }
}

unsafe extern "system" fn keyboard(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let key = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        if let Some(mut state) = HOOK.get() {
            let vk = key.vkCode as u16;
            let extended = key.flags & LLKHF_EXTENDED != 0;
            let released = key.flags & LLKHF_UP != 0;
            if let Some(index) = modifier_index(vk, key.scanCode, extended) {
                if released {
                    state.held &= !(1 << index);
                } else {
                    state.held |= 1 << index;
                }
                HOOK.set(Some(state));
            } else if let Some(binding) = state
                .binding
                .filter(|binding| physical_key(vk, key.scanCode, extended) == binding.key)
            {
                let consumed = if key.flags & LLKHF_UP == 0 {
                    if !state.down {
                        state.consumed = held_modifiers(state.held) == binding.modifiers
                            && state.held & 0b1100_0000 == 0
                            && unsafe { PostMessageW(state.owner as HWND, ACTIVATED, 0, 0) != 0 };
                        state.down = true;
                    }
                    state.consumed
                } else {
                    let was_consumed = state.consumed;
                    state.down = false;
                    state.consumed = false;
                    was_consumed
                };
                HOOK.set(Some(state));
                if consumed {
                    return 1;
                }
            } else if state.binding.is_none()
                && unsafe { GetForegroundWindow() == state.owner as HWND }
                && !matches!(vk, VK_TAB | VK_RETURN | VK_SPACE)
            {
                if !released {
                    let modifiers = held_modifiers(state.held);
                    let win = state.held & 0b1100_0000 != 0;
                    let flags = (key.scanCode & 0xff)
                        | (u32::from(extended) << 8)
                        | (modifiers << 9)
                        | (u32::from(win) << 14);
                    unsafe {
                        PostMessageW(
                            state.owner as HWND,
                            RECORDED,
                            usize::from(vk),
                            flags as LPARAM,
                        );
                    }
                }
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

pub fn self_test() {
    assert_eq!(Binding::default().to_string(), "F12");
    assert_eq!(physical_key(VK_DELETE, 0x53, false), NUMPAD_DELETE);
    assert_eq!(physical_key(VK_DECIMAL, 0x53, false), NUMPAD_DELETE);
    assert_eq!(physical_key(VK_DELETE, 0x53, true), VK_DELETE);
    assert_eq!(physical_key(VK_BROWSER_SEARCH, 0, false), VK_BROWSER_SEARCH);
    let binding = Binding {
        key: NUMPAD_DELETE,
        modifiers: MOD_CONTROL,
    };
    assert!(binding.valid() && binding.special());
    assert_eq!(binding.to_string(), "Ctrl+NumPad Delete");
    assert!(!Binding {
        key: b'A' as u16,
        modifiers: 0
    }
    .valid());
}
