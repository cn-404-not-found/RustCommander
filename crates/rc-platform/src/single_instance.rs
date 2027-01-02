use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use interprocess::local_socket::{
    prelude::*, GenericFilePath, GenericNamespaced, ListenerOptions, Name, NameType, Stream,
};
use serde::{Deserialize, Serialize};

use crate::PlatformError;

const MAX_IPC_LINE_BYTES: u64 = 128 * 1024;
const MAX_CONCURRENT_IPC_READERS: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceMessage {
    pub paths: Vec<PathBuf>,
    #[serde(default)]
    pub select: bool,
    #[serde(default)]
    pub new_tab: bool,
}

pub struct SingleInstanceGuard {
    shutdown: Arc<AtomicBool>,
    _listener_thread: thread::JoinHandle<()>,
    pub incoming: Option<Receiver<InstanceMessage>>,
    socket_key: String,
    socket_path: Option<PathBuf>,
}

fn normalized_config_key_input(config_dir: &Path) -> String {
    let resolved = std::fs::canonicalize(config_dir).unwrap_or_else(|_| config_dir.to_path_buf());
    let raw = resolved.to_string_lossy();
    #[cfg(windows)]
    {
        crate::strip_extended_path_prefix(&raw).to_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

fn socket_key_for_config(config_dir: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    normalized_config_key_input(config_dir).hash(&mut hasher);
    #[cfg(unix)]
    {
        let uid = unsafe { libc::geteuid() };
        uid.hash(&mut hasher);
    }
    format!("rustcommander-{:016x}.sock", hasher.finish())
}

fn socket_fs_path(key: &str) -> PathBuf {
    // Unix `sockaddr_un.sun_path` is only 104 bytes on macOS (108 on Linux).
    // Long `$TMPDIR` values (e.g. `/var/folders/...`) can exceed that limit and
    // trigger `ENAMETOOLONG`, which would silently disable persistence in `main.rs`.
    #[cfg(unix)]
    const MAX_SUN_PATH_BYTES: usize = 100;

    #[cfg(unix)]
    {
        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
            let dir = PathBuf::from(xdg);
            if dir.is_absolute() && dir.is_dir() {
                let candidate = dir.join(key);
                if candidate.as_os_str().len() <= MAX_SUN_PATH_BYTES {
                    return candidate;
                }
            }
        }
        let temp_candidate = std::env::temp_dir().join(key);
        if temp_candidate.as_os_str().len() <= MAX_SUN_PATH_BYTES {
            return temp_candidate;
        }
        PathBuf::from("/tmp").join(key)
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join(key)
    }
}

fn uses_fs_socket() -> bool {
    // On Windows, `GenericNamespaced` uses named pipes (no file).
    // On Linux, `GenericNamespaced` uses abstract namespace sockets (no file).
    // On macOS / other Unix, `GenericNamespaced` silently creates a real file in `/tmp`
    // even though `is_supported()` always returns `true`, leaving stale sockets behind
    // that fail with `EADDRINUSE` and disable persistence! Always track a filesystem path there.
    cfg!(all(unix, not(target_os = "linux"))) || !GenericNamespaced::is_supported()
}

fn make_name<'a>(key: &'a str, socket_path: Option<&'a Path>) -> Result<Name<'a>, PlatformError> {
    if let Some(path) = socket_path {
        path.to_fs_name::<GenericFilePath>()
            .map_err(|e| PlatformError::Ipc(e.to_string()))
    } else {
        key.to_ns_name::<GenericNamespaced>()
            .map_err(|e| PlatformError::Ipc(e.to_string()))
    }
}

fn forward_message(stream: &mut Stream, msg: &InstanceMessage) -> Result<(), PlatformError> {
    let line = serde_json_line(msg);
    stream
        .write_all(line.as_bytes())
        .map_err(|e| PlatformError::Ipc(format!("failed to forward IPC message: {e}")))?;
    stream
        .flush()
        .map_err(|e| PlatformError::Ipc(format!("failed to flush IPC message: {e}")))?;
    Ok(())
}

fn connect_with_retry(name: &Name<'_>) -> std::io::Result<Stream> {
    let mut last_err = None;
    for attempt in 0..4 {
        match Stream::connect(name.clone()) {
            Ok(s) => return Ok(s),
            Err(e) => {
                // Retry briefly on busy named pipe (ERROR_PIPE_BUSY = 231), WouldBlock,
                // or a transient ConnectionRefused during primary startup/replacement.
                let retryable = e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.raw_os_error() == Some(231)
                    || (e.kind() == std::io::ErrorKind::ConnectionRefused && attempt < 1);
                last_err = Some(e);
                if !retryable || attempt == 3 {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("IPC connect failed")))
}

fn is_stale_socket_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
    )
}

impl SingleInstanceGuard {
    /// Try claiming the primary instance slot for `config_dir`.
    /// Returns `Ok(Some(guard))` if primary, or `Ok(None)` if forwarded to an active instance.
    pub fn acquire_or_forward(
        config_dir: &Path,
        msg: &InstanceMessage,
    ) -> Result<Option<Self>, PlatformError> {
        let key = socket_key_for_config(config_dir);
        Self::acquire_or_forward_with_key(&key, msg)
    }

    pub fn acquire_or_forward_with_key(
        key: &str,
        msg: &InstanceMessage,
    ) -> Result<Option<Self>, PlatformError> {
        let socket_path = uses_fs_socket().then(|| socket_fs_path(key));
        Self::acquire_or_forward_inner(key, socket_path, msg)
    }

    fn acquire_or_forward_inner(
        key: &str,
        socket_path: Option<PathBuf>,
        msg: &InstanceMessage,
    ) -> Result<Option<Self>, PlatformError> {
        let name = make_name(key, socket_path.as_deref())?;
        let first_connect_err = match connect_with_retry(&name) {
            Ok(mut stream) => {
                forward_message(&mut stream, msg)?;
                return Ok(None);
            }
            Err(e) => e,
        };

        // Remove stale Unix socket file only on ConnectionRefused/NotFound before binding.
        if let Some(ref sp) = socket_path {
            if is_stale_socket_error(&first_connect_err) {
                let _ = std::fs::remove_file(sp);
            } else if sp.exists() {
                return Err(PlatformError::Ipc(first_connect_err.to_string()));
            }
        }

        // Disable interprocess's default reclaim_name(true) so SingleInstanceGuard::drop
        // is the sole unlinker and cannot race with a newly started primary instance.
        let listener = match ListenerOptions::new()
            .name(name)
            .reclaim_name(false)
            .create_sync()
        {
            Ok(l) => l,
            Err(first_err)
                if socket_path.is_some() && first_err.kind() == std::io::ErrorKind::AddrInUse =>
            {
                let sp = socket_path.as_deref().unwrap();
                let retry_name = make_name(key, Some(sp))?;
                // Another primary may have won the race between connect and bind; retry
                // connecting before deciding the socket file is stale.
                match connect_with_retry(&retry_name) {
                    Ok(mut stream) => {
                        forward_message(&mut stream, msg)?;
                        return Ok(None);
                    }
                    Err(e) if is_stale_socket_error(&e) => {
                        let _ = std::fs::remove_file(sp);
                    }
                    Err(e) => return Err(PlatformError::Ipc(e.to_string())),
                }
                let retry_bind_name = make_name(key, Some(sp))?;
                ListenerOptions::new()
                    .name(retry_bind_name)
                    .reclaim_name(false)
                    .create_sync()
                    .map_err(|e| PlatformError::Ipc(e.to_string()))?
            }
            Err(e) => return Err(PlatformError::Ipc(e.to_string())),
        };

        let (tx, rx) = mpsc::channel();
        let socket_key = key.to_string();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_listener = Arc::clone(&shutdown);
        let active_readers = Arc::new(AtomicUsize::new(0));
        let handle = thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                if shutdown_listener.load(Ordering::Acquire) {
                    break;
                }
                if active_readers.load(Ordering::Relaxed) >= MAX_CONCURRENT_IPC_READERS {
                    continue;
                }
                active_readers.fetch_add(1, Ordering::Relaxed);
                let tx_c = tx.clone();
                let active_c = Arc::clone(&active_readers);
                let _ = thread::spawn(move || {
                    struct ReaderGuard(Arc<AtomicUsize>);
                    impl Drop for ReaderGuard {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::Relaxed);
                        }
                    }
                    let _guard = ReaderGuard(active_c);
                    let mut reader = BufReader::new(conn).take(MAX_IPC_LINE_BYTES);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_ok() {
                        if let Some(parsed) = parse_json_line(&line) {
                            let _ = tx_c.send(parsed);
                        }
                    }
                });
            }
        });

        Ok(Some(Self {
            shutdown,
            _listener_thread: handle,
            incoming: Some(rx),
            socket_key,
            socket_path,
        }))
    }

    pub fn take_incoming(&mut self) -> Option<Receiver<InstanceMessage>> {
        self.incoming.take()
    }

    pub fn socket_key(&self) -> &str {
        &self.socket_key
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Best-effort self-connect unblocks `listener.incoming()` promptly.
        if let Ok(name) = make_name(&self.socket_key, self.socket_path.as_deref()) {
            let _ = Stream::connect(name);
        }
        if let Some(ref sp) = self.socket_path {
            let _ = std::fs::remove_file(sp);
        }
    }
}

fn encode_ipc_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn decode_ipc_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

// Lightweight line protocol avoids pulling serde_json just for one message struct.
fn serde_json_line(msg: &InstanceMessage) -> String {
    let mut fields = Vec::with_capacity(msg.paths.len() + 3);
    fields.push("v2".to_string());
    fields.push(if msg.select { "1" } else { "0" }.to_string());
    fields.push(if msg.new_tab { "1" } else { "0" }.to_string());
    for p in &msg.paths {
        fields.push(encode_ipc_field(&p.to_string_lossy()));
    }
    format!("{}\n", fields.join("\t"))
}

fn parse_json_line(line: &str) -> Option<InstanceMessage> {
    // Reject truncated messages (e.g. exceeding MAX_IPC_LINE_BYTES without newline).
    if !line.ends_with('\n') {
        return None;
    }
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Some(InstanceMessage::default());
    }
    let parts: Vec<&str> = trimmed.split('\t').collect();
    if parts.first() == Some(&"v2") && parts.len() >= 3 {
        let select = parts[1] == "1";
        let new_tab = parts[2] == "1";
        let paths = parts[3..]
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| PathBuf::from(decode_ipc_field(s)))
            .collect();
        return Some(InstanceMessage {
            paths,
            select,
            new_tab,
        });
    }
    let paths = parts.into_iter().map(PathBuf::from).collect();
    Some(InstanceMessage {
        paths,
        select: false,
        new_tab: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_instance_forwards_paths_to_primary() {
        let key = format!("rc-test-{}.sock", uuid::Uuid::new_v4());
        let primary =
            SingleInstanceGuard::acquire_or_forward_with_key(&key, &InstanceMessage::default())
                .unwrap()
                .expect("first launch should become primary");

        let forwarded = SingleInstanceGuard::acquire_or_forward_with_key(
            &key,
            &InstanceMessage {
                paths: vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")],
                select: true,
                new_tab: true,
            },
        )
        .unwrap();
        assert!(forwarded.is_none());

        let msg = primary
            .incoming
            .as_ref()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        assert_eq!(
            msg.paths,
            vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );
        assert!(msg.select);
        assert!(msg.new_tab);
    }

    #[test]
    fn parse_legacy_ipc_line() {
        let msg = parse_json_line("/tmp/foo\t/tmp/bar\n").unwrap();
        assert_eq!(
            msg.paths,
            vec![PathBuf::from("/tmp/foo"), PathBuf::from("/tmp/bar")]
        );
        assert!(!msg.select);
        assert!(!msg.new_tab);
    }

    #[test]
    fn ipc_v2_roundtrips_special_chars_and_rejects_truncation() {
        let orig = InstanceMessage {
            paths: vec![
                PathBuf::from("/tmp/a\tb\nc\rd\\e"),
                PathBuf::from("/tmp/plain"),
            ],
            select: true,
            new_tab: false,
        };
        let encoded = serde_json_line(&orig);
        assert_eq!(parse_json_line(&encoded), Some(orig));
        assert_eq!(parse_json_line("v2\t1\t0\t/tmp/truncated"), None);
    }

    #[test]
    fn socket_key_is_deterministic_for_same_dir() {
        let dir = tempfile::tempdir().unwrap();
        let k1 = socket_key_for_config(dir.path());
        let k2 = socket_key_for_config(dir.path());
        assert_eq!(k1, k2);
        assert!(k1.starts_with("rustcommander-"));
        assert!(k1.ends_with(".sock"));
    }

    #[cfg(unix)]
    #[test]
    fn stale_fs_socket_is_removed_and_reclaimed() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("stale.sock");
        // Create a stale socket file left behind after an unclean exit.
        {
            let _bound = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        }
        assert!(sock_path.exists());

        let guard = SingleInstanceGuard::acquire_or_forward_inner(
            "stale.sock",
            Some(sock_path.clone()),
            &InstanceMessage::default(),
        )
        .expect("stale fs socket should not fail with EADDRINUSE")
        .expect("should become primary instance");
        assert!(sock_path.exists());
        drop(guard);
        assert!(!sock_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn live_fs_socket_forwards_without_stealing() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("live.sock");
        let primary = SingleInstanceGuard::acquire_or_forward_inner(
            "live.sock",
            Some(sock_path.clone()),
            &InstanceMessage::default(),
        )
        .unwrap()
        .expect("first launch should become primary");

        let forwarded = SingleInstanceGuard::acquire_or_forward_inner(
            "live.sock",
            Some(sock_path.clone()),
            &InstanceMessage {
                paths: vec![PathBuf::from("/tmp/hello")],
                select: false,
                new_tab: true,
            },
        )
        .unwrap();
        assert!(forwarded.is_none());

        let msg = primary
            .incoming
            .as_ref()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        assert_eq!(msg.paths, vec![PathBuf::from("/tmp/hello")]);
        assert!(msg.new_tab);

        drop(primary);
        assert!(!sock_path.exists());
    }
}
