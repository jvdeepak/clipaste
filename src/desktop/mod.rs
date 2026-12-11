mod batch;
mod bridge;
mod config;
mod shortcut;
mod tray;
mod ui;

use std::{
    env, fs, io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{CreateEventW, CreateMutexW, ReleaseMutex, SetEvent, WaitForSingleObject},
    UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR},
};

fn wide(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

struct Handle(HANDLE);
impl Handle {
    fn new(handle: HANDLE) -> io::Result<Self> {
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct MutexHandle(Handle);
impl MutexHandle {
    fn new(name: &[u16]) -> io::Result<Self> {
        Handle::new(unsafe { CreateMutexW(null_mut(), 0, name.as_ptr()) }).map(Self)
    }
    fn wait(&self, delay: u32) -> io::Result<()> {
        match unsafe { WaitForSingleObject(self.0 .0, delay) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(()),
            WAIT_TIMEOUT => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Another Clipaste process is still running",
            )),
            _ => Err(io::Error::last_os_error()),
        }
    }
}
impl Drop for MutexHandle {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0 .0);
        }
    }
}

fn event(name: &str) -> io::Result<Handle> {
    Handle::new(unsafe { CreateEventW(null_mut(), 0, 0, wide(name).as_ptr()) })
}

const DESKTOP: &str = r"Local\clipaste-desktop";
const BRIDGE: &str = r"Local\clipaste-codex-bridge";
const SHOW: &str = r"Local\clipaste-desktop-show";
const QUIT: &str = r"Local\clipaste-desktop-quit";

fn shutdown(root: &Path) -> io::Result<()> {
    let quit = event(QUIT)?;
    unsafe {
        SetEvent(quit.0);
    }
    fs::write(root.join("bridge.stop"), b"")?;
    let desktop = MutexHandle::new(&wide(DESKTOP))?;
    desktop.wait(30_000)?;
    let bridge = MutexHandle::new(&wide(BRIDGE))?;
    bridge.wait(20_000)?;
    bridge::stop_installed_daemon(root)
}

fn self_test() -> io::Result<()> {
    let root = env::temp_dir().join(format!("clipaste-tray-test-{}", std::process::id()));
    fs::create_dir(&root)?;
    let result = (|| {
        config::self_test(&root)?;
        shortcut::self_test();
        tray::self_test()?;
        batch::self_test(&root)
    })();
    fs::remove_dir_all(root)?;
    result
}

fn start() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.as_slice() == ["--self-test"] {
        return self_test();
    }
    let root = PathBuf::from(
        env::var_os("LOCALAPPDATA")
            .ok_or_else(|| io::Error::other("Windows Local AppData is unavailable"))?,
    )
    .join("clipaste");
    fs::create_dir_all(&root)?;
    if args.as_slice() == ["--shutdown"] {
        return shutdown(&root);
    }
    let executable = env::current_exe()?;
    let directory = executable
        .parent()
        .ok_or_else(|| io::Error::other("Clipaste installation directory is unavailable"))?;
    if let [command, alias] = args.as_slice() {
        if command == "--configure-host" {
            return bridge::add_host(&root, directory, alias, true);
        }
    }
    let desktop = MutexHandle::new(&wide(DESKTOP))?;
    match desktop.wait(0) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            if !args.iter().any(|arg| arg == "--background") {
                unsafe {
                    SetEvent(event(SHOW)?.0);
                }
            }
            return Ok(());
        }
        Err(error) => return Err(error),
    }
    let bridge_lock = MutexHandle::new(&wide(BRIDGE))?;
    if bridge_lock.wait(0).is_err() {
        fs::write(root.join("bridge.stop"), b"")?;
        bridge_lock.wait(20_000)?;
    }
    match fs::remove_file(root.join("bridge.stop")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        result => result?,
    }
    ui::run(
        root,
        directory.to_owned(),
        event(SHOW)?,
        event(QUIT)?,
        args.iter().any(|arg| arg == "--background"),
    )
}

pub fn run() -> i32 {
    if let Err(error) = start() {
        let quiet = env::args()
            .any(|arg| arg == "--shutdown" || arg == "--self-test" || arg == "--configure-host");
        eprintln!("Clipaste: {error}");
        if !quiet {
            unsafe {
                MessageBoxW(
                    null_mut(),
                    wide(error.to_string()).as_ptr(),
                    wide("Clipaste").as_ptr(),
                    MB_ICONERROR,
                );
            }
        }
        1
    } else {
        0
    }
}
