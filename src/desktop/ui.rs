use super::{
    batch::{self, Batch, Preview},
    bridge::{self, Bridge, HostState},
    config,
    shortcut::{self, Binding, Hotkey},
    wide, Handle,
};
use image::RgbaImage;
use std::{
    cell::RefCell,
    io,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    ptr::{null, null_mut},
    sync::mpsc::{self, Receiver},
    thread,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WAIT_OBJECT_0, WPARAM},
    Graphics::Gdi::*,
    System::{
        DataExchange::{AddClipboardFormatListener, GetClipboardSequenceNumber},
        LibraryLoader::GetModuleHandleW,
        Threading::{WaitForSingleObject, CREATE_NO_WINDOW},
    },
    UI::{
        Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE},
        Shell::*,
        WindowsAndMessaging::*,
    },
};

const TRAY: u32 = WM_APP + 1;
const CLIPBOARD_RETRY: usize = 2;
const OPEN: u16 = 100;
const OPEN_BATCH: u16 = 101;
const SHORTCUT: u16 = 102;
const QUIT: u16 = 103;
const ADD: u16 = 104;
const START: u16 = 105;
const STOP: u16 = 106;
const RECONNECT: u16 = 107;
const LOG: u16 = 108;
const UPDATE_HOOK: u16 = 109;
const REMOVE: u16 = 110;
const CLEAR_CLIPBOARD: u16 = 111;
const FOLDER: u16 = 112;
const START_ALL: u16 = 113;
const STOP_ALL: u16 = 114;
const RECONNECT_ALL: u16 = 115;
const BRIDGE_LOG: u16 = 116;
const BATCH_START: u16 = 130;
const BATCH_FINISH: u16 = 131;
const BATCH_CLEAR: u16 = 132;
const BATCH_PREVIOUS: u16 = 133;
const BATCH_NEXT: u16 = 134;
const PAGE_SIZE: usize = 5;
const BATCH_CHECK: u16 = 140;
const BATCH_REMOVE: u16 = 150;
const ADD_SAVE: u16 = 160;
const ADD_CANCEL: u16 = 161;
const SHORTCUT_SAVE: u16 = 170;
const SHORTCUT_CANCEL: u16 = 171;
const SHORTCUT_OFF: u16 = 172;

thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }

struct Dashboard {
    window: HWND,
    status: HWND,
    hosts: HWND,
    clipboard: HWND,
    text: HWND,
}

struct BatchWindow {
    window: HWND,
    status: HWND,
    checks: [HWND; PAGE_SIZE],
    removes: [HWND; PAGE_SIZE],
    start: HWND,
    finish: HWND,
    clear: HWND,
    previous: HWND,
    next: HWND,
}

struct AddWindow {
    window: HWND,
    alias: HWND,
    install: HWND,
}
struct ShortcutWindow {
    window: HWND,
    status: HWND,
    save: HWND,
}

struct App {
    root: PathBuf,
    directory: PathBuf,
    bridge: Bridge,
    dashboard: Dashboard,
    batch_window: BatchWindow,
    add_window: AddWindow,
    shortcut_window: ShortcutWindow,
    batch: Batch,
    batch_page: usize,
    binding: Binding,
    candidate: Option<Binding>,
    hotkey: Hotkey,
    recorder: Hotkey,
    hotkey_error: Option<String>,
    show: Handle,
    quit: Handle,
    taskbar_created: u32,
    clipboard_sequence: Option<u32>,
    empty_sequence: Option<u32>,
    preview: Option<RgbaImage>,
    hosts: Vec<HostState>,
    pending: Option<Receiver<io::Result<()>>>,
    host_feedback: String,
    tray_label: String,
}

unsafe fn window(class: &str, title: &str, style: u32, bounds: [i32; 4]) -> io::Result<HWND> {
    let [x, y, width, height] = bounds;
    let handle = unsafe {
        CreateWindowExW(
            style,
            wide(class).as_ptr(),
            wide(title).as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            x,
            y,
            width,
            height,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null_mut(),
        )
    };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(handle)
    }
}

fn control(owner: HWND, class: &str, label: &str, id: u16, style: u32, bounds: [i32; 4]) -> HWND {
    let [x, y, width, height] = bounds;
    unsafe {
        let handle = CreateWindowExW(
            0,
            wide(class).as_ptr(),
            wide(label).as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            x,
            y,
            width,
            height,
            owner,
            id as usize as _,
            GetModuleHandleW(null()),
            null_mut(),
        );
        SendMessageW(
            handle,
            WM_SETFONT,
            GetStockObject(DEFAULT_GUI_FONT) as usize,
            1,
        );
        handle
    }
}
fn label(owner: HWND, text: &str, bounds: [i32; 4]) -> HWND {
    control(owner, "STATIC", text, 0, 0, bounds)
}
fn button(owner: HWND, text: &str, id: u16, bounds: [i32; 4]) -> HWND {
    control(owner, "BUTTON", text, id, WS_TABSTOP, bounds)
}
fn checkbox(owner: HWND, text: &str, id: u16, bounds: [i32; 4]) -> HWND {
    control(
        owner,
        "BUTTON",
        text,
        id,
        WS_TABSTOP | BS_AUTOCHECKBOX as u32,
        bounds,
    )
}

fn text(window: HWND, value: &str) {
    unsafe {
        SetWindowTextW(window, wide(value).as_ptr());
    }
}
fn checked(window: HWND) -> bool {
    unsafe { SendMessageW(window, BM_GETCHECK, 0, 0) == 1 }
}
fn set_checked(window: HWND, value: bool) {
    unsafe {
        SendMessageW(window, BM_SETCHECK, usize::from(value), 0);
    }
}
fn show(window: HWND, visible: bool) {
    unsafe {
        ShowWindow(window, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}
fn message(owner: HWND, detail: &str, icon: u32) -> i32 {
    unsafe {
        MessageBoxW(
            owner,
            wide(detail).as_ptr(),
            wide("Clipaste").as_ptr(),
            icon,
        )
    }
}
fn activate(window: HWND) {
    unsafe {
        ShowWindow(window, SW_RESTORE);
        let _ = SetForegroundWindow(window);
    }
}
fn open_path(path: &std::path::Path, executable: &str) -> io::Result<()> {
    Command::new(executable)
        .arg(path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

impl Dashboard {
    fn new() -> io::Result<Self> {
        let window = unsafe {
            window(
                "ClipasteDashboard",
                "Clipaste — SSH clipboard bridge",
                0,
                [CW_USEDEFAULT, CW_USEDEFAULT, 820, 568],
            )?
        };
        let status = label(window, "Starting bridge…", [16, 15, 775, 30]);
        let hosts = control(
            window,
            "LISTBOX",
            "",
            0,
            WS_BORDER | WS_VSCROLL | WS_TABSTOP | LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32,
            [16, 49, 772, 150],
        );
        for (index, (caption, id, width)) in [
            ("Add host…", ADD, 90),
            ("Start", START, 65),
            ("Stop", STOP, 65),
            ("Reconnect", RECONNECT, 91),
            ("Host log", LOG, 86),
            ("Update hook…", UPDATE_HOOK, 108),
            ("Remove", REMOVE, 82),
        ]
        .into_iter()
        .enumerate()
        {
            let offsets = [16, 111, 181, 251, 347, 438, 551];
            button(window, caption, id, [offsets[index], 210, width, 30]);
        }
        button(window, "Screenshot batch…", OPEN_BATCH, [638, 210, 150, 30]);
        let clipboard = label(window, "Current clipboard", [16, 257, 610, 24]);
        button(
            window,
            "Clear clipboard",
            CLEAR_CLIPBOARD,
            [653, 250, 135, 30],
        );
        let text = control(
            window,
            "EDIT",
            "",
            0,
            WS_BORDER
                | WS_VSCROLL
                | ES_MULTILINE as u32
                | ES_READONLY as u32
                | ES_AUTOVSCROLL as u32,
            [16, 290, 772, 212],
        );
        Ok(Self {
            window,
            status,
            hosts,
            clipboard,
            text,
        })
    }

    fn selected(&self) -> Option<usize> {
        let index = unsafe { SendMessageW(self.hosts, LB_GETCURSEL, 0, 0) };
        usize::try_from(index).ok()
    }

    fn refresh(&self, old: &[HostState], new: &[HostState]) {
        let selected = self
            .selected()
            .and_then(|index| old.get(index))
            .map(|host| host.alias.as_str());
        unsafe {
            SendMessageW(self.hosts, LB_RESETCONTENT, 0, 0);
        }
        for (i, host) in new.iter().enumerate() {
            let mut row = format!("{}    ·    {}", host.alias, host.state);
            if !host.error.is_empty() {
                row.push_str(&format!(
                    "    ·    {}",
                    host.error.replace(['\r', '\n'], " ")
                ));
            }
            unsafe {
                SendMessageW(self.hosts, LB_ADDSTRING, 0, wide(row).as_ptr() as LPARAM);
            }
            if selected.is_some_and(|alias| alias.eq_ignore_ascii_case(&host.alias)) {
                unsafe {
                    SendMessageW(self.hosts, LB_SETCURSEL, i, 0);
                }
            }
        }
    }
}

impl BatchWindow {
    fn new() -> io::Result<Self> {
        let window = unsafe {
            window(
                "ClipasteBatch",
                "Clipaste screenshot batch",
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
                [0, 0, 704, 239],
            )?
        };
        unsafe {
            SetLayeredWindowAttributes(window, 0, 244, LWA_ALPHA);
        }
        let checks = std::array::from_fn(|i| {
            checkbox(
                window,
                &format!("Image {}", i + 1),
                BATCH_CHECK + i as u16,
                [17 + i as i32 * 134, 111, 89, 22],
            )
        });
        let removes = std::array::from_fn(|i| {
            button(
                window,
                "×",
                BATCH_REMOVE + i as u16,
                [108 + i as i32 * 134, 110, 25, 23],
            )
        });
        let status = label(window, "", [17, 143, 658, 25]);
        let start = button(window, "Start collecting", BATCH_START, [17, 169, 119, 30]);
        let finish = button(window, "Finish batch", BATCH_FINISH, [144, 169, 103, 30]);
        let clear = button(window, "Clear batch", BATCH_CLEAR, [255, 169, 98, 30]);
        button(window, "Shortcut…", SHORTCUT, [365, 169, 99, 30]);
        let previous = button(window, "Previous", BATCH_PREVIOUS, [507, 169, 85, 30]);
        let next = button(window, "Next", BATCH_NEXT, [600, 169, 76, 30]);
        Ok(Self {
            window,
            status,
            checks,
            removes,
            start,
            finish,
            clear,
            previous,
            next,
        })
    }

    fn refresh(&self, batch: &Batch, page: usize) {
        for i in 0..PAGE_SIZE {
            let index = page * PAGE_SIZE + i;
            let shot = batch.shots.get(index);
            show(self.checks[i], shot.is_some());
            show(self.removes[i], shot.is_some() && batch.collecting);
            set_checked(self.checks[i], shot.is_some_and(|shot| shot.checked));
            text(self.checks[i], &format!("Image {}", index + 1));
            unsafe {
                EnableWindow(self.checks[i], i32::from(batch.collecting));
            }
        }
        unsafe {
            EnableWindow(self.start, i32::from(!batch.collecting));
            EnableWindow(self.previous, i32::from(page > 0));
            EnableWindow(
                self.next,
                i32::from((page + 1) * PAGE_SIZE < batch.shots.len()),
            );
            EnableWindow(
                self.finish,
                i32::from(batch.collecting && batch.selected() != 0),
            );
            EnableWindow(
                self.clear,
                i32::from(batch.collecting || !batch.shots.is_empty()),
            );
            InvalidateRect(self.window, null(), 1);
        }
        let mut status = if batch.collecting {
            format!(
                "{} collected · {} selected",
                batch.shots.len(),
                batch.selected()
            )
        } else if batch.shots.is_empty() {
            "Start collecting, then copy images in Windows.".to_owned()
        } else {
            format!(
                "{} ready. Use $clipboards in your remote Codex prompt.",
                batch.shots.len()
            )
        };
        let pages = batch.shots.len().div_ceil(PAGE_SIZE);
        if pages > 1 {
            status.push_str(&format!(" · Page {} of {pages}", page + 1));
        }
        text(self.status, &status);
    }
}

impl AddWindow {
    fn new() -> io::Result<Self> {
        let window = unsafe {
            window(
                "ClipasteDialog",
                "Add Clipaste SSH host",
                WS_EX_TOOLWINDOW,
                [CW_USEDEFAULT, CW_USEDEFAULT, 450, 181],
            )?
        };
        label(
            window,
            "SSH alias from your Windows OpenSSH configuration",
            [16, 15, 395, 22],
        );
        let alias = control(
            window,
            "EDIT",
            "",
            0,
            WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
            [16, 40, 405, 24],
        );
        let install = checkbox(
            window,
            "Install or update the remote Codex hook",
            0,
            [16, 72, 398, 24],
        );
        button(window, "Add host", ADD_SAVE, [231, 104, 90, 29]);
        button(window, "Cancel", ADD_CANCEL, [331, 104, 90, 29]);
        Ok(Self {
            window,
            alias,
            install,
        })
    }
}

impl ShortcutWindow {
    fn new() -> io::Result<Self> {
        let window = unsafe {
            window(
                "ClipasteDialog",
                "Screenshot batch shortcut",
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                [CW_USEDEFAULT, CW_USEDEFAULT, 500, 173],
            )?
        };
        label(
            window,
            "Press the key or combination you want to use.",
            [16, 16, 454, 22],
        );
        let status = label(window, "", [16, 44, 454, 35]);
        button(window, "Turn off", SHORTCUT_OFF, [16, 87, 89, 29]);
        let save = button(window, "Save shortcut", SHORTCUT_SAVE, [257, 87, 115, 29]);
        button(window, "Cancel", SHORTCUT_CANCEL, [379, 87, 91, 29]);
        Ok(Self {
            window,
            status,
            save,
        })
    }
}

impl App {
    fn refresh_batch(&mut self) {
        self.batch_page = self
            .batch_page
            .min(self.batch.shots.len().saturating_sub(1) / PAGE_SIZE);
        self.batch_window.refresh(&self.batch, self.batch_page);
    }

    fn update_clipboard(&mut self) {
        let window = self.dashboard.window;
        unsafe {
            if matches!(self.layout_clipboard(), Ok(true)) {
                KillTimer(window, CLIPBOARD_RETRY);
            } else {
                SetTimer(window, CLIPBOARD_RETRY, 25, None);
            }
        }
    }

    fn layout_clipboard(&mut self) -> io::Result<bool> {
        let sequence = unsafe { GetClipboardSequenceNumber() };
        if self.clipboard_sequence == Some(sequence) {
            return Ok(true);
        }
        let preview = batch::read()?;
        if sequence != unsafe { GetClipboardSequenceNumber() } {
            return Ok(false);
        }
        if self.batch.collecting
            && matches!(preview, Preview::Empty)
            && self.empty_sequence != Some(sequence)
        {
            // Some clipboard providers publish the selection before the image is readable.
            self.empty_sequence = Some(sequence);
            return Ok(false);
        }
        self.empty_sequence = None;
        self.clipboard_sequence = Some(sequence);
        match self.batch.capture(&preview, sequence) {
            Ok(true) => {
                let added = self.batch.shots.len() - 1;
                if self.batch_page >= added.saturating_sub(1) / PAGE_SIZE {
                    self.batch_page = added / PAGE_SIZE;
                }
                self.refresh_batch();
            }
            Err(error) => text(self.batch_window.status, &error.to_string()),
            Ok(false) => (),
        }
        self.preview = None;
        match preview {
            Preview::Empty => {
                text(
                    self.dashboard.clipboard,
                    "Current clipboard — Empty or unsupported format",
                );
                text(self.dashboard.text, "");
            }
            Preview::Text(value) => {
                text(self.dashboard.clipboard, "Current clipboard — Text");
                text(self.dashboard.text, &value);
            }
            Preview::Image(image) => {
                text(
                    self.dashboard.clipboard,
                    &format!(
                        "Current clipboard — Image · {} × {} pixels",
                        image.width(),
                        image.height()
                    ),
                );
                self.preview = Some(image.thumbnail(770, 210).to_rgba8());
            }
        }
        show(self.dashboard.text, self.preview.is_none());
        unsafe {
            InvalidateRect(self.dashboard.window, null(), 1);
        }
        Ok(true)
    }

    fn tray(&mut self, action: u32) {
        let label = if self.batch.collecting {
            format!(
                "Clipaste | {} screenshots collected",
                self.batch.shots.len()
            )
        } else {
            format!(
                "Clipaste | {}/{} hosts connected",
                self.hosts
                    .iter()
                    .filter(|host| host.state == "connected")
                    .count(),
                self.hosts.len()
            )
        };
        if action == NIM_MODIFY && label == self.tray_label {
            return;
        }
        self.tray_label = label;
        unsafe {
            let mut icon: NOTIFYICONDATAW = std::mem::zeroed();
            icon.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            icon.uID = 1;
            icon.hWnd = self.dashboard.window;
            icon.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            icon.uCallbackMessage = TRAY;
            icon.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
            for (output, unit) in icon.szTip.iter_mut().zip(wide(&self.tray_label)) {
                *output = unit;
            }
            Shell_NotifyIconW(action, &icon);
        }
    }

    fn tray_menu(&self) {
        unsafe {
            let menu = CreatePopupMenu();
            let batch = if self.hotkey_error.is_some() || self.binding == Binding::OFF {
                "Screenshot batch".to_owned()
            } else {
                format!("Screenshot batch\t{}", self.binding)
            };
            for (caption, id) in [
                ("Open Clipaste", OPEN),
                (&batch, OPEN_BATCH),
                ("Batch shortcut…", SHORTCUT),
                ("Start all hosts", START_ALL),
                ("Stop all hosts", STOP_ALL),
                ("Reconnect all", RECONNECT_ALL),
                ("Bridge log", BRIDGE_LOG),
                ("Open logs folder", FOLDER),
                ("Quit Clipaste and stop bridge", QUIT),
            ] {
                AppendMenuW(menu, MF_STRING, usize::from(id), wide(caption).as_ptr());
            }
            let mut point = POINT { x: 0, y: 0 };
            GetCursorPos(&mut point);
            SetForegroundWindow(self.dashboard.window);
            let command = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                point.x,
                point.y,
                0,
                self.dashboard.window,
                null(),
            );
            DestroyMenu(menu);
            if command != 0 {
                PostMessageW(self.dashboard.window, WM_COMMAND, command as usize, 0);
            }
            PostMessageW(self.dashboard.window, WM_NULL, 0, 0);
        }
    }

    fn open_batch(&self) {
        if unsafe { IsWindowVisible(self.shortcut_window.window) } != 0 {
            activate(self.shortcut_window.window);
            return;
        }
        unsafe {
            if IsWindowVisible(self.batch_window.window) == 0 {
                let mut point = POINT { x: 0, y: 0 };
                GetCursorPos(&mut point);
                let display = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
                let mut info: MONITORINFO = std::mem::zeroed();
                info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                if GetMonitorInfoW(display, &mut info) != 0 {
                    let area = info.rcWork;
                    SetWindowPos(
                        self.batch_window.window,
                        HWND_TOPMOST,
                        (area.right - 720).max(area.left),
                        (area.bottom - 255).max(area.top),
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
        activate(self.batch_window.window);
    }

    fn open_shortcut(&mut self) {
        self.hotkey = Hotkey::Off;
        self.candidate = None;
        let current = self
            .hotkey_error
            .clone()
            .unwrap_or_else(|| format!("Current shortcut: {}", self.binding));
        text(self.shortcut_window.status, &current);
        unsafe {
            EnableWindow(self.shortcut_window.save, 0);
        }
        activate(self.shortcut_window.window);
        unsafe {
            SetFocus(self.shortcut_window.window);
        }
        self.recorder = Hotkey::recorder(self.shortcut_window.window).unwrap_or(Hotkey::Off);
    }

    fn record(&mut self, key: u16, flags: LPARAM, captured: bool) {
        if key == VK_ESCAPE {
            self.resume_shortcut();
            return;
        }
        let result = if captured {
            Binding::captured(key, flags).map(Some)
        } else {
            Binding::recorded(key, flags)
        };
        match result {
            Ok(None) => (),
            Ok(Some(binding)) => {
                text(self.shortcut_window.status, &format!("Detected: {binding}"));
                self.candidate = Some(binding);
                unsafe {
                    EnableWindow(self.shortcut_window.save, 1);
                }
            }
            Err(error) => {
                self.candidate = None;
                text(self.shortcut_window.status, error);
                unsafe {
                    EnableWindow(self.shortcut_window.save, 0);
                }
            }
        }
    }

    fn resume_shortcut(&mut self) {
        self.recorder = Hotkey::Off;
        show(self.shortcut_window.window, false);
        self.candidate = None;
        match Hotkey::register(self.dashboard.window, self.binding) {
            Ok(hotkey) => {
                self.hotkey = hotkey;
                self.hotkey_error = None;
            }
            Err(error) => {
                self.hotkey_error = Some(error.to_string());
            }
        }
    }

    fn save_shortcut(&mut self, binding: Binding) {
        match Hotkey::register(self.dashboard.window, binding).and_then(|hotkey| {
            binding.save(&self.root)?;
            Ok(hotkey)
        }) {
            Ok(hotkey) => {
                self.recorder = Hotkey::Off;
                self.binding = binding;
                self.hotkey = hotkey;
                self.hotkey_error = None;
                self.candidate = None;
                show(self.shortcut_window.window, false);
            }
            Err(error) => text(self.shortcut_window.status, &error.to_string()),
        }
    }

    fn tick(&mut self) {
        if unsafe { WaitForSingleObject(self.quit.0, 0) } == WAIT_OBJECT_0
            || self.root.join("bridge.stop").exists()
        {
            unsafe {
                PostQuitMessage(0);
            }
            return;
        }
        if unsafe { WaitForSingleObject(self.show.0, 0) } == WAIT_OBJECT_0 {
            activate(self.dashboard.window);
        }
        self.update_clipboard();
        if self.batch.expired() {
            let sequence = unsafe { GetClipboardSequenceNumber() };
            match self.batch.clear(sequence) {
                Ok(()) => self.refresh_batch(),
                Err(error) => text(self.batch_window.status, &error.to_string()),
            }
        }
        if let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    self.host_feedback = result.err().map_or_else(
                        || "SSH host settings updated.".into(),
                        |error| error.to_string(),
                    );
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.host_feedback = "Host setup ended unexpectedly.".into();
                }
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        if let Ok(snapshot) = self.bridge.status.lock() {
            if self.hosts != snapshot.hosts {
                self.dashboard.refresh(&self.hosts, &snapshot.hosts);
                self.hosts.clone_from(&snapshot.hosts);
            }
            let connected = self
                .hosts
                .iter()
                .filter(|host| host.state == "connected")
                .count();
            let summary = if !self.host_feedback.is_empty() {
                self.host_feedback.clone()
            } else if !snapshot.error.is_empty() {
                snapshot.error.clone()
            } else {
                format!("{connected} of {} hosts connected · private account access · images expire after 24 hours", self.hosts.len())
            };
            text(self.dashboard.status, &summary);
        }
        self.tray(NIM_MODIFY);
    }

    fn host_task(&mut self, alias: String, add: bool, install: bool) -> io::Result<()> {
        if self.pending.is_some() {
            return Err(io::Error::other("A host update is already running."));
        }
        if !config::valid_alias(&alias) {
            return Err(io::Error::other("Enter a valid Windows SSH alias."));
        }
        let (send, recv) = mpsc::channel();
        let (root, directory) = (self.root.clone(), self.directory.clone());
        self.pending = Some(recv);
        self.host_feedback = format!("Working on {alias}…");
        thread::spawn(move || {
            let result = if add {
                bridge::add_host(&root, &directory, &alias, install)
            } else {
                bridge::install(&root, &directory, &alias)
            };
            let _ = send.send(result);
        });
        Ok(())
    }

    fn preferred_host(&self) -> io::Result<HostState> {
        self.dashboard
            .selected()
            .and_then(|index| self.hosts.get(index))
            .cloned()
            .ok_or_else(|| io::Error::other("Select an SSH host first."))
    }

    fn command(&mut self, id: u16) -> io::Result<()> {
        let sequence = unsafe { GetClipboardSequenceNumber() };
        match id {
            OPEN => activate(self.dashboard.window),
            OPEN_BATCH => self.open_batch(),
            SHORTCUT => self.open_shortcut(),
            QUIT => unsafe {
                PostQuitMessage(0);
            },
            ADD => {
                text(self.add_window.alias, "");
                set_checked(self.add_window.install, true);
                activate(self.add_window.window);
                unsafe {
                    SetFocus(self.add_window.alias);
                }
            }
            ADD_SAVE => {
                let mut alias = [0u16; 256];
                let count = unsafe {
                    GetWindowTextW(
                        self.add_window.alias,
                        alias.as_mut_ptr(),
                        alias.len() as i32,
                    )
                };
                self.host_task(
                    String::from_utf16_lossy(&alias[..count as usize])
                        .trim()
                        .to_owned(),
                    true,
                    checked(self.add_window.install),
                )?;
                show(self.add_window.window, false);
            }
            ADD_CANCEL => show(self.add_window.window, false),
            SHORTCUT_CANCEL => self.resume_shortcut(),
            SHORTCUT_SAVE => {
                if let Some(binding) = self.candidate {
                    self.save_shortcut(binding);
                }
            }
            SHORTCUT_OFF => self.save_shortcut(Binding::OFF),
            START | STOP | REMOVE | START_ALL | STOP_ALL => {
                let chosen = if matches!(id, START_ALL | STOP_ALL) {
                    None
                } else {
                    Some(self.preferred_host()?.alias)
                };
                if id == REMOVE
                    && message(
                        self.dashboard.window,
                        &format!("Remove {}?", chosen.as_deref().unwrap_or_default()),
                        MB_YESNO | MB_ICONQUESTION,
                    ) != IDYES
                {
                    return Ok(());
                }
                config::update(&self.root, |hosts| {
                    if id == REMOVE {
                        hosts.retain(|host| {
                            chosen
                                .as_ref()
                                .is_none_or(|alias| !host.alias.eq_ignore_ascii_case(alias))
                        });
                    } else {
                        for host in hosts.iter_mut().filter(|host| {
                            chosen
                                .as_ref()
                                .is_none_or(|alias| host.alias.eq_ignore_ascii_case(alias))
                        }) {
                            host.enabled = matches!(id, START | START_ALL);
                        }
                    }
                })?;
                self.host_feedback.clear();
            }
            RECONNECT | RECONNECT_ALL => {
                let host = if id == RECONNECT {
                    Some(self.preferred_host()?.alias)
                } else {
                    None
                };
                let _ = self.bridge.reconnect.send(host);
                self.host_feedback.clear();
            }
            UPDATE_HOOK => self.host_task(self.preferred_host()?.alias, false, true)?,
            LOG | BRIDGE_LOG => {
                let name = if id == LOG {
                    self.preferred_host()?.log
                } else {
                    "bridge.log".into()
                };
                let path = self.root.join(name);
                if !path.is_file() {
                    return Err(io::Error::other("No log has been written yet."));
                }
                open_path(&path, "notepad.exe")?;
            }
            FOLDER => open_path(&self.root, "explorer.exe")?,
            CLEAR_CLIPBOARD => {
                batch::clear_clipboard(self.dashboard.window)?;
                self.update_clipboard();
            }
            BATCH_START => {
                self.batch.start(sequence)?;
                self.refresh_batch();
            }
            BATCH_FINISH => {
                if !self.layout_clipboard()? {
                    return Err(io::Error::other(
                        "The clipboard is changing. Try Finish batch again.",
                    ));
                }
                self.batch.finish(unsafe { GetClipboardSequenceNumber() })?;
                self.batch_page = 0;
                self.refresh_batch();
            }
            BATCH_CLEAR => {
                self.batch.clear(sequence)?;
                self.refresh_batch();
            }
            BATCH_PREVIOUS => {
                self.batch_page = self.batch_page.saturating_sub(1);
                self.refresh_batch();
            }
            BATCH_NEXT => {
                self.batch_page += 1;
                self.refresh_batch();
            }
            id if (BATCH_CHECK..BATCH_CHECK + PAGE_SIZE as u16).contains(&id) => {
                let slot = usize::from(id - BATCH_CHECK);
                let index = self.batch_page * PAGE_SIZE + slot;
                if self.batch.collecting {
                    if let Some(shot) = self.batch.shots.get_mut(index) {
                        shot.checked = checked(self.batch_window.checks[slot]);
                    }
                    self.refresh_batch();
                }
            }
            id if (BATCH_REMOVE..BATCH_REMOVE + PAGE_SIZE as u16).contains(&id) => {
                let index = self.batch_page * PAGE_SIZE + usize::from(id - BATCH_REMOVE);
                if self.batch.collecting && index < self.batch.shots.len() {
                    self.batch.shots.remove(index);
                    self.refresh_batch();
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn paint(&self, window: HWND) {
        unsafe {
            let mut paint = std::mem::zeroed();
            let dc = BeginPaint(window, &mut paint);
            if window == self.batch_window.window {
                for (i, shot) in self
                    .batch
                    .shots
                    .iter()
                    .skip(self.batch_page * PAGE_SIZE)
                    .take(PAGE_SIZE)
                    .enumerate()
                {
                    draw(dc, &shot.preview, [17 + i as i32 * 134, 18, 116, 84]);
                }
            } else if let Some(preview) = &self.preview {
                draw(dc, preview, [16, 290, 772, 212]);
            }
            EndPaint(window, &paint);
        }
    }
}

unsafe fn draw(dc: HDC, image: &RgbaImage, area: [i32; 4]) {
    let [left, top, width, height] = area;
    let (w, h) = (image.width() as i32, image.height() as i32);
    let mut pixels = image.as_raw().clone();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = w;
    info.bmiHeader.biHeight = -h;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    unsafe {
        StretchDIBits(
            dc,
            left + (width - w) / 2,
            top + (height - h) / 2,
            w,
            h,
            0,
            0,
            w,
            h,
            pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let handled = APP.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return false;
        };
        let Some(app) = slot.as_mut() else {
            return false;
        };
        match msg {
            WM_COMMAND => {
                let id = wp as u16;
                if let Err(error) = app.command(id) {
                    message(window, &error.to_string(), MB_ICONWARNING);
                }
            }
            WM_TIMER if wp == CLIPBOARD_RETRY => app.update_clipboard(),
            WM_TIMER => app.tick(),
            WM_CLIPBOARDUPDATE => unsafe {
                SetTimer(window, CLIPBOARD_RETRY, 25, None);
            },
            WM_CLOSE if window == app.shortcut_window.window => app.resume_shortcut(),
            WM_CLOSE => show(window, false),
            WM_PAINT if window == app.batch_window.window || window == app.dashboard.window => {
                app.paint(window)
            }
            shortcut::RECORDED
                if window == app.shortcut_window.window
                    && unsafe { IsWindowVisible(window) } != 0 =>
            {
                app.record(wp as u16, lp, true);
            }
            TRAY if lp as u32 == WM_LBUTTONDBLCLK => activate(app.dashboard.window),
            TRAY if lp as u32 == WM_RBUTTONUP || lp as u32 == WM_CONTEXTMENU => app.tray_menu(),
            WM_QUERYENDSESSION => return false,
            WM_ENDSESSION if wp != 0 => unsafe {
                PostQuitMessage(0);
            },
            _ if app.taskbar_created != 0 && msg == app.taskbar_created => app.tray(NIM_ADD),
            _ if app.hotkey.accepts(msg, wp) => app.open_batch(),
            _ => return false,
        }
        true
    });
    if handled {
        0
    } else {
        unsafe { DefWindowProcW(window, msg, wp, lp) }
    }
}

pub fn run(
    root: PathBuf,
    directory: PathBuf,
    show_event: Handle,
    quit: Handle,
    background: bool,
) -> io::Result<()> {
    for class in ["ClipasteDashboard", "ClipasteBatch", "ClipasteDialog"] {
        unsafe {
            let name = wide(class);
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.hInstance = GetModuleHandleW(null());
            wc.lpfnWndProc = Some(procedure);
            wc.lpszClassName = name.as_ptr();
            wc.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
            wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
            wc.hbrBackground = (COLOR_WINDOW + 1) as _;
            if RegisterClassW(&wc) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    let dashboard = Dashboard::new()?;
    let batch_window = BatchWindow::new()?;
    let add_window = AddWindow::new()?;
    let shortcut_window = ShortcutWindow::new()?;
    let batch = Batch::new(&root)?;
    let window = dashboard.window;
    let (binding, mut hotkey_error) = Binding::load(&root);
    let hotkey = Hotkey::register(window, binding).unwrap_or_else(|error| {
        hotkey_error = Some(error.to_string());
        Hotkey::Off
    });
    let taskbar_created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    let bridge = Bridge::start(root.clone(), directory.clone());
    let mut app = App {
        root,
        directory,
        bridge,
        dashboard,
        batch_window,
        add_window,
        shortcut_window,
        batch,
        batch_page: 0,
        binding,
        candidate: None,
        hotkey,
        recorder: Hotkey::Off,
        hotkey_error,
        quit,
        show: show_event,
        taskbar_created,
        clipboard_sequence: None,
        empty_sequence: None,
        preview: None,
        hosts: Vec::new(),
        pending: None,
        host_feedback: String::new(),
        tray_label: String::new(),
    };
    app.refresh_batch();
    app.tray(NIM_ADD);
    let shortcut_dialog = app.shortcut_window.window;
    APP.with(|slot| *slot.borrow_mut() = Some(app));
    unsafe {
        AddClipboardFormatListener(window);
        SetTimer(window, 1, 400, None);
        if !background {
            activate(window);
        }
        let mut input = std::mem::zeroed::<MSG>();
        while GetMessageW(&mut input, null_mut(), 0, 0) > 0 {
            let recording = IsWindowVisible(shortcut_dialog) != 0
                && GetAncestor(input.hwnd, GA_ROOT) == shortcut_dialog;
            if recording
                && matches!(input.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                && !matches!(input.wParam, 0x09 | 0x0d | 0x20)
            {
                APP.with(|slot| {
                    if let Some(app) = slot.borrow_mut().as_mut() {
                        app.record(input.wParam as u16, input.lParam, false);
                    }
                });
                continue;
            }
            let root = GetAncestor(input.hwnd, GA_ROOT);
            if !root.is_null() && IsDialogMessageW(root, &input) != 0 {
                continue;
            }
            TranslateMessage(&input);
            DispatchMessageW(&input);
        }
        KillTimer(window, 1);
        KillTimer(window, CLIPBOARD_RETRY);
        windows_sys::Win32::System::DataExchange::RemoveClipboardFormatListener(window);
    }
    if let Some(mut app) = APP.with(|slot| slot.borrow_mut().take()) {
        app.tray(NIM_DELETE);
        let _ = app.batch.clear(unsafe { GetClipboardSequenceNumber() });
    }
    Ok(())
}
