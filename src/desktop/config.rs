use super::{wide, MutexHandle};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub alias: String,
    #[serde(default = "default_port")]
    pub remote_port: u16,
    #[serde(default)]
    pub remote_socket: Option<String>,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

const fn default_port() -> u16 {
    18340
}
const fn enabled() -> bool {
    true
}

impl Host {
    pub fn new(alias: String, remote_socket: Option<String>) -> Self {
        Self {
            alias,
            remote_port: default_port(),
            remote_socket,
            enabled: true,
        }
    }
    pub fn socket(&self) -> Option<&str> {
        self.remote_socket
            .as_deref()
            .filter(|value| !value.is_empty())
    }
}

#[derive(Deserialize, Serialize)]
struct Config {
    version: u8,
    hosts: Vec<Host>,
}

pub fn valid_alias(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"_.@-".contains(&byte))
}

pub fn valid_socket(value: &str) -> bool {
    value.len() < 100
        && value.starts_with('/')
        && value.ends_with("/bridge.sock")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./-".contains(&byte))
        && !value.split('/').any(|part| part == "..")
}

pub fn read<T: for<'a> Deserialize<'a>>(path: &Path) -> io::Result<T> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub fn load(root: &Path) -> io::Result<Vec<Host>> {
    let config: Config = match read(&root.join("bridge-hosts.json")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let mut seen = HashSet::new();
    if config.version != 1
        || config.hosts.iter().any(|host| {
            !valid_alias(&host.alias)
                || host.remote_port == 0
                || host.socket().is_some_and(|socket| !valid_socket(socket))
                || !seen.insert(host.alias.to_ascii_lowercase())
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid or duplicate host in bridge-hosts.json",
        ));
    }
    Ok(config.hosts)
}

pub fn update(root: &Path, change: impl FnOnce(&mut Vec<Host>)) -> io::Result<()> {
    let lock = MutexHandle::new(&wide(r"Local\clipaste-codex-config"))?;
    lock.wait(10_000)?;
    let mut hosts = load(root)?;
    change(&mut hosts);
    write(
        &root.join("bridge-hosts.json"),
        &Config { version: 1, hosts },
    )
}

pub fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    atomic(path, |file| {
        serde_json::to_writer(file, value).map_err(io::Error::other)
    })
}

pub fn atomic(path: &Path, write: impl FnOnce(&mut fs::File) -> io::Result<()>) -> io::Result<()> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let temporary = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let result = write(&mut file).and_then(|()| file.flush());
    drop(file);
    let result = result.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn self_test(root: &Path) -> io::Result<()> {
    let path = root.join("bridge-hosts.json");
    let legacy = b"\xef\xbb\xbf{\"version\":1,\"hosts\":[{\"alias\":\"legacy\",\"remotePort\":18341},{\"alias\":\"existing\",\"enabled\":false,\"remoteSocket\":\"/home/test/.codex/clipaste/bridge.sock\"}]}";
    fs::write(&path, legacy)?;
    let original = load(root)?;
    assert_eq!(fs::read(&path)?, legacy);
    assert_eq!(original.len(), 2);
    assert_eq!(original[0].remote_port, 18341);
    assert!(original[0].enabled);
    assert!(!original[1].enabled);
    assert!(original[1].socket().is_some());
    update(root, |hosts| hosts[0].enabled = false)?;
    let changed = load(root)?;
    assert_eq!(changed[1], original[1]);
    assert!(!changed[0].enabled);
    assert!(!valid_alias("-override"));
    assert!(!valid_socket("/tmp/../bridge.sock"));
    Ok(())
}
