use super::{
    config::{self, Host},
    wide, Handle,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, CREATE_NO_WINDOW,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    },
    UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, PostMessageW, HWND_MESSAGE, WM_CLOSE,
    },
};

pub const ARCHIVE: &str = "codex-screenshot-batch.zip";
const ENDPOINT: &str = "127.0.0.1:18340";
const SSH_OPTIONS: &[&str] = &[
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ForwardAgent=no",
    "-o",
    "ForwardX11=no",
];
const HOOK_ARGS: &str = "~/.local/bin/uv run --offline --no-project --python 3.11 ~/.local/share/clipaste-codex/clipboard_hook.py";

fn hidden(path: impl AsRef<Path>) -> Command {
    let mut command = Command::new(path.as_ref());
    command
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null());
    command
}

fn ssh(name: &str) -> Command {
    let mut path = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    path.push("System32");
    path.push("OpenSSH");
    path.push(name);
    hidden(path)
}

fn log(root: &Path, name: &str, detail: &str) {
    let path = root.join(name);
    if fs::metadata(&path).is_ok_and(|info| info.len() > 1_048_576) {
        let _ = fs::rename(&path, path.with_extension("log.previous"));
    }
    if let Ok(mut file) = OpenOptions::new().append(true).create(true).open(path) {
        let _ = writeln!(file, "{detail}");
    }
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn output(command: &mut Command) -> io::Result<String> {
    let mut child = Process(
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    fn read(pipe: impl Read + Send + 'static) -> JoinHandle<io::Result<String>> {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.take(1024 * 1024).read_to_end(&mut bytes)?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        })
    }
    let stdout = read(child.0.stdout.take().expect("stdout pipe"));
    let stderr = read(child.0.stderr.take().expect("stderr pipe"));
    let expires = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.0.try_wait()? {
            let out = stdout
                .join()
                .map_err(|_| io::Error::other("Could not read SSH output"))??;
            let err = stderr
                .join()
                .map_err(|_| io::Error::other("Could not read SSH errors"))??;
            return if status.success() {
                Ok(out)
            } else {
                Err(io::Error::other(format!(
                    "SSH setup failed ({status}). {}",
                    err.trim()
                )))
            };
        }
        if Instant::now() >= expires {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "SSH setup timed out",
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn validate_ssh(alias: &str) -> io::Result<()> {
    if !config::valid_alias(alias) {
        return Err(io::Error::other("Enter a valid SSH alias."));
    }
    let config = output(ssh("ssh.exe").args(["-G", alias]))?;
    if config.lines().any(|line| {
        matches!(
            line.split_whitespace().next(),
            Some("remoteforward" | "localforward" | "dynamicforward")
        )
    }) {
        return Err(io::Error::other(
            "This SSH alias inherits a port forward. Use an alias without inherited forwards.",
        ));
    }
    Ok(())
}

fn remote(alias: &str, command: &str) -> io::Result<String> {
    output(ssh("ssh.exe").args(SSH_OPTIONS).args([
        "-n",
        "-o",
        "ClearAllForwardings=yes",
        alias,
        command,
    ]))
}

pub fn install(root: &Path, directory: &Path, alias: &str) -> io::Result<()> {
    let result = (|| {
        validate_ssh(alias)?;
        remote(alias, "mkdir -p ~/.local/share/clipaste-codex")?;
        output(
            ssh("scp.exe")
                .args(SSH_OPTIONS)
                .arg(directory.join("clipboard_hook.py"))
                .arg(format!(
                    "{alias}:.local/share/clipaste-codex/clipboard_hook.py"
                )),
        )?;
        remote(
            alias,
            &format!("{HOOK_ARGS} install --private-socket --cleanup-timer"),
        )?;
        Ok(())
    })();
    if let Err(ref error) = result {
        log(root, "setup.log", &format!("{alias}: {error}"));
    }
    result
}

fn prepare(alias: &str) -> io::Result<String> {
    validate_ssh(alias)?;
    #[derive(serde::Deserialize)]
    struct Socket {
        socket: String,
    }
    let value = remote(alias, &format!("{HOOK_ARGS} prepare-socket"))?;
    let socket: Socket = serde_json::from_str(value.trim()).map_err(io::Error::other)?;
    if !config::valid_socket(&socket.socket) {
        return Err(io::Error::other(
            "The remote private socket path is invalid.",
        ));
    }
    Ok(socket.socket)
}

pub fn add_host(root: &Path, directory: &Path, alias: &str, install_hook: bool) -> io::Result<()> {
    if install_hook {
        install(root, directory, alias)?;
    }
    let socket = prepare(alias)?;
    config::update(root, |hosts| {
        if let Some(host) = hosts
            .iter_mut()
            .find(|host| host.alias.eq_ignore_ascii_case(alias))
        {
            host.remote_socket = Some(socket);
        } else {
            hosts.push(Host::new(alias.to_owned(), Some(socket)));
        }
    })
}

fn host_log(alias: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(alias.to_ascii_lowercase().as_bytes());
    let key: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    format!("ssh-{key}.stderr.log")
}

struct Tunnel {
    host: Host,
    child: Option<Process>,
    preparing: Option<Receiver<io::Result<String>>>,
    confirmed: Arc<AtomicBool>,
    next: Instant,
    failures: u32,
    error: String,
}

impl Tunnel {
    fn new(host: Host) -> Self {
        Self {
            host,
            child: None,
            preparing: None,
            confirmed: Arc::new(AtomicBool::new(false)),
            next: Instant::now(),
            failures: 0,
            error: String::new(),
        }
    }

    fn poll(&mut self, root: &Path, directory: &Path) -> io::Result<()> {
        if let Some(child) = &mut self.child {
            return match child.0.try_wait()? {
                None => {
                    if self.confirmed.load(Ordering::Relaxed) {
                        self.failures = 0;
                    }
                    Ok(())
                }
                Some(status) => Err(io::Error::other(format!(
                    "SSH exited {status}. See Host log."
                ))),
            };
        }
        if Instant::now() < self.next {
            return Ok(());
        }
        let socket = if let Some(preparing) = &self.preparing {
            match preparing.try_recv() {
                Ok(result) => {
                    self.preparing = None;
                    result?
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(io::Error::other("SSH preparation ended unexpectedly."))
                }
            }
        } else {
            let (send, recv) = mpsc::channel();
            self.preparing = Some(recv);
            let (root, directory, host) =
                (root.to_owned(), directory.to_owned(), self.host.clone());
            thread::spawn(move || {
                let result = (|| {
                    if host.socket().is_none() {
                        install(&root, &directory, &host.alias)?;
                    }
                    prepare(&host.alias)
                })();
                let _ = send.send(result);
            });
            return Ok(());
        };
        if self.host.socket() != Some(&socket) {
            config::update(root, |hosts| {
                if let Some(host) = hosts
                    .iter_mut()
                    .find(|host| host.alias.eq_ignore_ascii_case(&self.host.alias))
                {
                    host.remote_socket = Some(socket.clone());
                }
            })?;
            self.host.remote_socket = Some(socket.clone());
        }
        let mut child = ssh("ssh.exe")
            .args(SSH_OPTIONS)
            .args([
                "-N",
                "-T",
                "-v",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "-o",
                "ControlMaster=no",
                "-o",
                "ControlPath=none",
                "-R",
                &format!("{socket}:{ENDPOINT}"),
                &self.host.alias,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let stderr = child.stderr.take().expect("SSH stderr pipe");
        let confirmed = Arc::new(AtomicBool::new(false));
        self.confirmed = confirmed.clone();
        let root = root.to_owned();
        let name = host_log(&self.host.alias);
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if line.contains("remote forward success for:") {
                    confirmed.store(true, Ordering::Relaxed);
                }
                log(&root, &name, &line);
            }
        });
        self.error.clear();
        self.child = Some(Process(child));
        Ok(())
    }

    fn state(&self) -> HostState {
        let state = if self.child.is_some() {
            if self.confirmed.load(Ordering::Relaxed) {
                "connected"
            } else {
                "connecting"
            }
        } else if self.preparing.is_some() {
            "preparing"
        } else {
            "retrying"
        };
        HostState::new(
            &self.host,
            state,
            self.error.clone(),
            self.child.as_ref().map_or(0, |c| c.0.id()),
        )
    }

    fn failed(&mut self, error: io::Error) {
        self.child = None;
        self.preparing = None;
        self.error = error.to_string();
        self.failures += 1;
        self.next = Instant::now() + Duration::from_secs((5 << (self.failures - 1).min(4)).min(60));
    }
}

#[derive(Clone, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostState {
    pub alias: String,
    pub state: &'static str,
    pub error: String,
    pub log: String,
    remote_port: u16,
    pid: u32,
}
impl HostState {
    fn new(host: &Host, state: &'static str, error: String, pid: u32) -> Self {
        Self {
            alias: host.alias.clone(),
            state,
            error,
            log: host_log(&host.alias),
            remote_port: host.remote_port,
            pid,
        }
    }
}

#[derive(Clone, Default)]
pub struct Status {
    pub hosts: Vec<HostState>,
    pub error: String,
}

pub struct Bridge {
    pub status: Arc<Mutex<Status>>,
    pub reconnect: mpsc::Sender<Option<String>>,
    exit: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Bridge {
    pub fn start(root: PathBuf, directory: PathBuf) -> Self {
        let (reconnect, requests) = mpsc::channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let exit = Arc::new(AtomicBool::new(false));
        let (published, stopped) = (status.clone(), exit.clone());
        let worker =
            thread::spawn(move || supervisor(&root, &directory, &published, &stopped, requests));
        Self {
            status,
            reconnect,
            exit,
            worker: Some(worker),
        }
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.exit.store(true, Ordering::Relaxed);
        let _ = self.reconnect.send(None);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn status_json(status: &Status) -> serde_json::Value {
    let mut clock = unsafe { std::mem::zeroed() };
    unsafe {
        windows_sys::Win32::System::SystemInformation::GetSystemTime(&mut clock);
    }
    serde_json::json!({
        "version": 2, "supervisorPid": std::process::id(), "configError": status.error, "hosts": status.hosts,
        "updatedAt": format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", clock.wYear, clock.wMonth, clock.wDay, clock.wHour, clock.wMinute, clock.wSecond),
    })
}

fn supervisor(
    root: &Path,
    directory: &Path,
    published: &Mutex<Status>,
    stopped: &AtomicBool,
    requests: Receiver<Option<String>>,
) {
    let mut tunnels = BTreeMap::<String, Tunnel>::new();
    let mut hosts = Vec::new();
    let mut daemon = None;
    let mut daemon_check = Instant::now();
    let mut daemon_error = String::new();
    let mut reconnect = None;
    let stop_path = root.join("bridge.stop");
    let status_path = root.join("bridge-status.json");
    log(root, "bridge.log", "Native Rust desktop bridge started");
    while !stopped.load(Ordering::Relaxed) && !stop_path.exists() {
        let config_error = match config::load(root) {
            Ok(current) => {
                hosts = current;
                String::new()
            }
            Err(error) => format!("Cannot read bridge-hosts.json. {error}"),
        };
        if Instant::now() >= daemon_check {
            daemon_error = ensure_daemon(root, directory, &mut daemon)
                .err()
                .map_or_else(String::new, |e| e.to_string());
            daemon_check = Instant::now() + Duration::from_secs(5);
        }
        let mut changes: Vec<Option<String>> = reconnect
            .take()
            .into_iter()
            .chain(requests.try_iter())
            .collect();
        if let Ok(files) = fs::read_dir(root.join("bridge-requests")) {
            #[derive(serde::Deserialize)]
            struct Request {
                action: String,
                alias: String,
            }
            for file in files
                .flatten()
                .filter(|file| file.path().extension().is_some_and(|ext| ext == "json"))
            {
                if let Ok(request) = config::read::<Request>(&file.path()) {
                    if request.action == "reconnect" {
                        changes.push((!request.alias.is_empty()).then_some(request.alias));
                    }
                }
                let _ = fs::remove_file(file.path());
            }
        }
        tunnels.retain(|key, tunnel| {
            !changes.iter().any(|alias| {
                alias
                    .as_ref()
                    .is_none_or(|alias| alias.eq_ignore_ascii_case(key))
            }) && hosts.iter().any(|host| {
                host.enabled
                    && host.alias.eq_ignore_ascii_case(key)
                    && host.remote_port == tunnel.host.remote_port
            })
        });
        let mut states = Vec::new();
        for host in &hosts {
            if !host.enabled {
                states.push(HostState::new(host, "stopped", String::new(), 0));
                continue;
            }
            let tunnel = tunnels
                .entry(host.alias.to_ascii_lowercase())
                .or_insert_with(|| Tunnel::new(host.clone()));
            if let Err(error) = tunnel.poll(root, directory) {
                tunnel.failed(error);
            }
            states.push(tunnel.state());
        }
        states.sort_by_key(|state| state.alias.to_ascii_lowercase());
        let status = Status {
            hosts: states,
            error: if config_error.is_empty() {
                daemon_error.clone()
            } else {
                config_error
            },
        };
        if let Err(error) = config::write(&status_path, &status_json(&status)) {
            log(
                root,
                "bridge.log",
                &format!("Cannot update status: {error}"),
            );
        }
        if let Ok(mut snapshot) = published.lock() {
            *snapshot = status;
        }
        reconnect = requests.recv_timeout(Duration::from_millis(700)).ok();
    }
    drop(tunnels);
    if daemon.is_some() {
        let _ = stop_installed_daemon(directory);
    }
    drop(daemon);
    let _ = fs::remove_file(status_path);
}

fn ensure_daemon(root: &Path, directory: &Path, running: &mut Option<Process>) -> io::Result<()> {
    let address: SocketAddr = ENDPOINT.parse().expect("valid loopback endpoint");
    if let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(250)) {
        stream.set_read_timeout(Some(Duration::from_millis(800)))?;
        stream.set_write_timeout(Some(Duration::from_millis(800)))?;
        stream.write_all(b"GET /health HTTP/1.0\r\n\r\n")?;
        let mut response = String::new();
        stream.take(4096).read_to_string(&mut response)?;
        let body = response
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .unwrap_or_default();
        let json: serde_json::Value = serde_json::from_str(body).map_err(io::Error::other)?;
        if json["mode"] == "server-only" {
            return Ok(());
        }
        return Err(io::Error::other(
            "Clipboard daemon is not in server-only mode. Quit the other daemon and retry.",
        ));
    }
    if let Some(process) = running {
        if process.0.try_wait()?.is_none() {
            return Ok(());
        }
    }
    let stdout = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("daemon.log"))?;
    let stderr = stdout.try_clone()?;
    *running = Some(Process(
        hidden(directory.join("clipaste.exe"))
            .env("CLIPASTE_SERVER_ONLY", "1")
            .env("CLIPASTE_DESKTOP_BATCH", root.join(ARCHIVE))
            .stdout(stdout)
            .stderr(stderr)
            .spawn()?,
    ));
    Ok(())
}

pub fn stop_installed_daemon(directory: &Path) -> io::Result<()> {
    unsafe {
        let window = FindWindowExW(
            HWND_MESSAGE,
            null_mut(),
            wide("clipaste_hidden").as_ptr(),
            std::ptr::null(),
        );
        if window.is_null() {
            return Ok(());
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        let process = Handle::new(OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        ))?;
        let mut buffer = vec![0u16; 32768];
        let mut length = buffer.len() as u32;
        if QueryFullProcessImageNameW(process.0, 0, buffer.as_mut_ptr(), &mut length) == 0 {
            return Err(io::Error::last_os_error());
        }
        let image = String::from_utf16_lossy(&buffer[..length as usize]);
        if image.eq_ignore_ascii_case(&directory.join("clipaste.exe").to_string_lossy()) {
            PostMessageW(window, WM_CLOSE, 0, 0);
            if WaitForSingleObject(process.0, 5000) == windows_sys::Win32::Foundation::WAIT_TIMEOUT
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The previous clipaste.exe did not stop",
                ));
            }
        }
    }
    Ok(())
}
