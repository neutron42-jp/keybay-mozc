use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use prost::Message;
use tracing::{debug, info, warn};

use crate::proto::mozc::{commands, ipc};

const MOZC_SERVER_CANDIDATES: &[&str] = &[
    "/usr/libexec/fcitx5-mozc/mozc_server",
    "/usr/libexec/mozc/mozc_server",
];

#[derive(Debug, Clone)]
pub struct MozcIpcClient {
    config_dir: PathBuf,
    timeout: Duration,
}

impl MozcIpcClient {
    pub fn new(config_dir: Option<PathBuf>) -> Self {
        let dir = config_dir.unwrap_or_else(default_mozc_config_dir);
        Self {
            config_dir: dir,
            timeout: Duration::from_secs(5),
        }
    }

    pub fn session_ipc_path(&self) -> PathBuf {
        self.config_dir.join(".session.ipc")
    }

    fn load_socket_addr(&self) -> Result<SocketAddr> {
        let ipc_file = self.session_ipc_path();
        let bytes = std::fs::read(&ipc_file)
            .with_context(|| format!("failed to read mozc IPC file {}", ipc_file.display()))?;
        let info = ipc::IpcPathInfo::decode(&bytes[..])
            .with_context(|| format!("failed to decode IPCPathInfo from {}", ipc_file.display()))?;
        let key = info
            .key
            .filter(|k| !k.is_empty())
            .ok_or_else(|| anyhow!("mozc .session.ipc missing key"))?;

        // Standard Linux Mozc abstract socket name: "\0tmp/.mozc.<key>.session"
        let mut abstract_name = Vec::with_capacity(64);
        abstract_name.extend_from_slice(b"tmp/.mozc.");
        abstract_name.extend_from_slice(key.as_bytes());
        abstract_name.extend_from_slice(b".session");
        Ok(SocketAddr::from_abstract_name(&abstract_name)?)
    }

    fn connect(&self) -> Result<UnixStream> {
        let addr = self.load_socket_addr()?;
        let stream = UnixStream::connect_addr(&addr)?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        Ok(stream)
    }

    pub fn ensure_server(&self) -> Result<()> {
        if self.connect().is_ok() {
            return Ok(());
        }

        let Some(server_bin) = find_mozc_server_bin() else {
            bail!("mozc_server binary not found in standard paths");
        };
        info!(bin = %server_bin.display(), "launching mozc_server");
        Command::new(server_bin)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to spawn {}", server_bin.display()))?;

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if self.connect().is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        bail!("timed out waiting for mozc_server IPC socket")
    }

    pub fn call(&self, input: &commands::Input) -> Result<commands::Output> {
        let payload = input.encode_to_vec();
        let mut last_err = None;
        for attempt in 0..2 {
            let mut stream = match self.connect() {
                Ok(s) => s,
                Err(e) => {
                    if attempt == 0 {
                        debug!("mozc IPC connect failed ({e}); attempting to ensure server");
                        self.ensure_server()?;
                        continue;
                    }
                    return Err(e);
                }
            };

            if let Err(e) = stream.write_all(&payload) {
                last_err = Some(anyhow!(e));
                continue;
            }
            let _ = stream.shutdown(Shutdown::Write);

            let mut resp_bytes = Vec::with_capacity(4096);
            if let Err(e) = stream.read_to_end(&mut resp_bytes) {
                last_err = Some(anyhow!(e));
                continue;
            }
            if resp_bytes.is_empty() {
                last_err = Some(anyhow!("empty response from mozc_server"));
                continue;
            }
            let output = commands::Output::decode(&resp_bytes[..])
                .context("failed to decode mozc::commands::Output")?;
            return Ok(output);
        }

        Err(last_err.unwrap_or_else(|| anyhow!("mozc IPC call failed")))
    }
}

fn find_mozc_server_bin() -> Option<&'static Path> {
    MOZC_SERVER_CANDIDATES
        .iter()
        .map(Path::new)
        .find(|p| p.is_file())
}

pub fn default_mozc_config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("MOZC_CONFIGURATION_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(".config/mozc");
    }
    warn!("HOME not set; falling back to /tmp/.mozc");
    PathBuf::from("/tmp/.mozc")
}
