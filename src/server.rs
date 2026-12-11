use crate::common::{self, LatestImage};
use std::fs::File;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const MAX_BATCH: u64 = 161 * 1024 * 1024;
const BATCH_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// Start HTTP server in a background thread.
/// Serves the latest screenshot PNG on GET /clipboard/image.
pub fn start(latest: LatestImage, server_only: bool) -> std::io::Result<()> {
    let addr = format!("127.0.0.1:{}", common::DEFAULT_PORT);
    // Bind before the watcher starts, so a stale daemon/tunnel cannot be mistaken
    // for this process's successfully published clipboard.
    let listener = TcpListener::bind(&addr)?;
    let batch = if cfg!(windows) && server_only {
        std::env::var_os("CLIPASTE_DESKTOP_BATCH").map(|path| Arc::<Path>::from(Path::new(&path)))
    } else {
        None
    };
    common::log(&format!("http server listening on {addr}"));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let latest = latest.clone();
            let batch = batch.clone();
            std::thread::spawn(move || {
                handle_request(stream, latest, server_only, batch.as_deref())
            });
        }
    });
    Ok(())
}

/// `mode` appears only in server-only mode, so `doctor` can explain why local
/// paste gets no file path. Every /health reader matches substrings, so older
/// clients keep accepting the body.
pub(crate) fn health_body(server_only: bool) -> String {
    let mode = if server_only {
        ",\"mode\":\"server-only\""
    } else {
        ""
    };
    format!(
        "{{\"status\":\"ok\",\"version\":\"{}\"{mode}}}",
        common::VERSION
    )
}

fn handle_request(
    mut stream: std::net::TcpStream,
    latest: LatestImage,
    server_only: bool,
    batch: Option<&Path>,
) {
    let mut buf = [0u8; 2048];
    let n = match stream.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return,
    };
    let request = String::from_utf8_lossy(&buf[..n]);
    let first_line = request.lines().next().unwrap_or("");

    if first_line.starts_with("GET /health") {
        let body = health_body(server_only);
        respond(&mut stream, 200, "application/json", body.as_bytes());
    } else if first_line.starts_with("GET /clipboard/type") {
        let has_image = current_image(&latest, batch).is_some();
        let body = if has_image {
            "{\"type\":\"image\",\"format\":\"png\"}"
        } else {
            "{\"type\":\"empty\"}"
        };
        respond(&mut stream, 200, "application/json", body.as_bytes());
    } else if first_line.starts_with("GET /clipboard/batch ") {
        match batch {
            Some(path) => serve_batch(&mut stream, path),
            None => respond(&mut stream, 404, "text/plain", b"batch unavailable"),
        }
    } else if first_line.starts_with("GET /clipboard/image") {
        let path = current_image(&latest, batch);
        match path {
            Some(p) => match std::fs::read(&p) {
                Ok(data) => respond(&mut stream, 200, "image/png", &data),
                Err(_) => respond(&mut stream, 404, "text/plain", b"file not found"),
            },
            None => respond(&mut stream, 204, "text/plain", b""),
        }
    } else {
        respond(&mut stream, 404, "text/plain", b"not found");
    }
}

fn current_image(latest: &LatestImage, _batch: Option<&Path>) -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    if let Some(batch) = _batch {
        match std::fs::read_to_string(batch.with_file_name("single-clipboard.batch")) {
            Ok(mode) => {
                let sequence = unsafe {
                    windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber()
                };
                if mode
                    .parse::<u32>()
                    .map_or(true, |guarded| guarded == sequence)
                {
                    return None;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return None,
        }
        return crate::windows::current_image(latest);
    }
    latest.lock().ok().and_then(|g| g.clone())
}

fn serve_batch(stream: &mut std::net::TcpStream, path: &Path) {
    // The tray replaces this file atomically. An open handle always reads one batch.
    let result = File::open(path).and_then(|file| {
        let info = file.metadata()?;
        let fresh = info.modified()?.elapsed().unwrap_or_default() < BATCH_RETENTION;
        Ok((file, info.len(), fresh))
    });
    match result {
        Ok((file, length, true)) if (1..=MAX_BATCH).contains(&length) => {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(8)));
            if respond_header(stream, 200, "application/zip", length).is_ok() {
                let _ = std::io::copy(&mut file.take(length), stream);
            }
        }
        Ok((_, _, false)) => respond(stream, 204, "text/plain", b""),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            respond(stream, 204, "text/plain", b"");
        }
        _ => respond(
            stream,
            500,
            "text/plain",
            b"could not read screenshot batch",
        ),
    }
}

fn respond_header(
    stream: &mut std::net::TcpStream,
    status: u16,
    content_type: &str,
    length: u64,
) -> std::io::Result<()> {
    let status_text = match status {
        200 => "OK",
        204 => "No Content",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Unknown",
    };
    let header = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: {content_type}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes())
}

fn respond(stream: &mut std::net::TcpStream, status: u16, content_type: &str, body: &[u8]) {
    if respond_header(stream, status, content_type, body.len() as u64).is_ok() {
        let _ = stream.write_all(body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, FileTimes};
    use std::net::{Shutdown, TcpStream};
    use std::sync::Mutex;
    use std::time::SystemTime;

    fn get(path: &str, archive: Option<&Path>) -> Vec<u8> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        write!(client, "GET {path} HTTP/1.1\r\n\r\n").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let (stream, _) = listener.accept().unwrap();
        handle_request(stream, Arc::new(Mutex::new(None)), true, archive);
        let mut output = Vec::new();
        client.read_to_end(&mut output).unwrap();
        output
    }

    #[test]
    fn screenshot_batch_requires_desktop_and_a_fresh_archive() {
        let path = std::env::temp_dir().join(format!("clipaste-batch-test-{}", std::process::id()));
        assert!(get("/clipboard/batch", None).starts_with(b"HTTP/1.1 404"));
        assert!(get("/clipboard/batch", Some(&path)).starts_with(b"HTTP/1.1 204"));
        fs::write(&path, b"test archive").unwrap();
        let batch = get("/clipboard/batch", Some(&path));
        assert!(batch.starts_with(b"HTTP/1.1 200"));
        assert!(batch.ends_with(b"\r\n\r\ntest archive"));
        assert!(get("/clipboard/image", Some(&path)).starts_with(b"HTTP/1.1 204"));
        let old = SystemTime::now() - BATCH_RETENTION - Duration::from_secs(1);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(old))
            .unwrap();
        assert!(get("/clipboard/batch", Some(&path)).starts_with(b"HTTP/1.1 204"));
        fs::remove_file(path).unwrap();
    }
}
