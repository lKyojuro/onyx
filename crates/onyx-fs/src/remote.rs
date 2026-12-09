//! Non-blocking remote virtual filesystem client for `ftp://` (RFC 959 async TCP)
//! and `sftp://` (Windows OpenSSH `sftp.exe` in batch mode with `CREATE_NO_WINDOW`).

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use onyx_core::{
    FileAttributes, FileEntry, FileKind, OnyxError, OnyxResult, RemoteProtocol, RemoteVirtualPath,
    infer_type_label, normalize_display_path,
};
use std::fmt;
use std::future::Future;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use tracing::debug;

const IO_CHUNK_BYTES: usize = 64 * 1024;
const REMOTE_TIMEOUT: Duration = Duration::from_secs(12);
/// Upper bound for one `sftp.exe` batch run. `ConnectTimeout` only covers the TCP/SSH
/// handshake, so without this a black-holed transfer would pin a blocking worker forever.
const SFTP_EXEC_TIMEOUT: Duration = Duration::from_secs(30 * 60);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
static NEXT_DL_TMP_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_SFTP_UPLOAD_ID: AtomicU64 = AtomicU64::new(1);

/// Session-only credentials supplied by the user when connecting to a remote server.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RemoteCredentials {
    pub username: Option<String>,
    pub password: Option<String>,
    pub key_path: Option<PathBuf>,
}

impl fmt::Debug for RemoteCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteCredentials")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("key_path", &self.key_path)
            .finish()
    }
}

/// Stateless async remote filesystem client routing `ftp://` and `sftp://` requests off the UI thread.
#[derive(Debug, Default, Clone, Copy)]
pub struct RemoteClient;

impl RemoteClient {
    /// Verifies authentication and readability of `vpath`.
    pub async fn test_connection(
        vpath: &RemoteVirtualPath,
        creds: &RemoteCredentials,
        cancel: CancellationToken,
    ) -> OnyxResult<()> {
        match vpath.protocol {
            RemoteProtocol::Ftp => {
                let mut session = FtpSession::connect(vpath, creds, &cancel).await?;
                session.cwd(&vpath.remote_path, &cancel).await?;
                let _ = session.quit().await;
                Ok(())
            }
            RemoteProtocol::Sftp => {
                let _ = sftp_list_dir(vpath, creds, cancel).await?;
                Ok(())
            }
        }
    }

    /// Lists files and folders at remote directory `vpath`.
    pub async fn list_dir(
        vpath: &RemoteVirtualPath,
        creds: &RemoteCredentials,
        cancel: CancellationToken,
    ) -> OnyxResult<Vec<FileEntry>> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        match vpath.protocol {
            RemoteProtocol::Ftp => {
                let mut session = FtpSession::connect(vpath, creds, &cancel).await?;
                let entries = session.list_dir(vpath, &cancel).await?;
                let _ = session.quit().await;
                Ok(entries)
            }
            RemoteProtocol::Sftp => sftp_list_dir(vpath, creds, cancel).await,
        }
    }

    /// Downloads remote file `vpath` atomically into local path `local_dest`, returning bytes copied.
    pub async fn download_file(
        vpath: &RemoteVirtualPath,
        local_dest: &Path,
        creds: &RemoteCredentials,
        cancel: CancellationToken,
    ) -> OnyxResult<u64> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        match vpath.protocol {
            RemoteProtocol::Ftp => {
                let mut session = FtpSession::connect(vpath, creds, &cancel).await?;
                let bytes = session.download_file(vpath, local_dest, &cancel).await?;
                let _ = session.quit().await;
                Ok(bytes)
            }
            RemoteProtocol::Sftp => sftp_download_file(vpath, local_dest, creds, cancel).await,
        }
    }

    /// Uploads local file `local_src` to remote path `dest_vpath`, returning bytes transferred.
    pub async fn upload_file(
        local_src: &Path,
        dest_vpath: &RemoteVirtualPath,
        creds: &RemoteCredentials,
        cancel: CancellationToken,
    ) -> OnyxResult<u64> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        match dest_vpath.protocol {
            RemoteProtocol::Ftp => {
                let mut session = FtpSession::connect(dest_vpath, creds, &cancel).await?;
                let bytes = session.upload_file(local_src, dest_vpath, &cancel).await?;
                let _ = session.quit().await;
                Ok(bytes)
            }
            RemoteProtocol::Sftp => sftp_upload_file(local_src, dest_vpath, creds, cancel).await,
        }
    }

    /// Creates remote directory `vpath`.
    pub async fn create_dir(
        vpath: &RemoteVirtualPath,
        creds: &RemoteCredentials,
        cancel: CancellationToken,
    ) -> OnyxResult<()> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        match vpath.protocol {
            RemoteProtocol::Ftp => {
                let mut session = FtpSession::connect(vpath, creds, &cancel).await?;
                session.create_dir(&vpath.remote_path, &cancel).await?;
                let _ = session.quit().await;
                Ok(())
            }
            RemoteProtocol::Sftp => sftp_create_dir(vpath, creds, cancel).await,
        }
    }

    /// Renames `from_vpath` to `to_vpath` on the remote server.
    pub async fn rename_entry(
        from_vpath: &RemoteVirtualPath,
        to_vpath: &RemoteVirtualPath,
        creds: &RemoteCredentials,
        cancel: CancellationToken,
    ) -> OnyxResult<()> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        match from_vpath.protocol {
            RemoteProtocol::Ftp => {
                let mut session = FtpSession::connect(from_vpath, creds, &cancel).await?;
                session
                    .rename_entry(&from_vpath.remote_path, &to_vpath.remote_path, &cancel)
                    .await?;
                let _ = session.quit().await;
                Ok(())
            }
            RemoteProtocol::Sftp => sftp_rename_entry(from_vpath, to_vpath, creds, cancel).await,
        }
    }

    /// Deletes a remote file or empty directory at `vpath`.
    pub async fn delete_entry(
        vpath: &RemoteVirtualPath,
        is_dir: bool,
        creds: &RemoteCredentials,
        cancel: CancellationToken,
    ) -> OnyxResult<()> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        match vpath.protocol {
            RemoteProtocol::Ftp => {
                let mut session = FtpSession::connect(vpath, creds, &cancel).await?;
                session
                    .delete_entry(&vpath.remote_path, is_dir, &cancel)
                    .await?;
                let _ = session.quit().await;
                Ok(())
            }
            RemoteProtocol::Sftp => sftp_delete_entry(vpath, is_dir, creds, cancel).await,
        }
    }
}

async fn with_timeout_cancel<T, F>(cancel: &CancellationToken, fut: F) -> OnyxResult<T>
where
    F: Future<Output = OnyxResult<T>>,
{
    tokio::select! {
        () = cancel.cancelled() => Err(OnyxError::Cancelled),
        timed = tokio::time::timeout(REMOTE_TIMEOUT, fut) => {
            timed.map_err(|_| OnyxError::OperationFailed {
                message: "Remote operation timed out.".to_string(),
            })?
        }
    }
}

fn validate_ftp_line_arg(value: &str, label: &str) -> OnyxResult<()> {
    if value.contains(['\r', '\n', '\0']) {
        return Err(OnyxError::InvalidPath {
            message: format!("Invalid control character in FTP {label}"),
        });
    }
    Ok(())
}

// ---- Pure-Rust Async RFC 959 FTP Engine ----

/// Deletes a partially written FTP download temp file unless it was handed over to the caller.
///
/// A download writes into `.onyx_ftp_tmp_<pid>_<id>` and renames it into place only after the
/// transfer completed. Every exit in between — a read timeout, a cancel token, an unexpected
/// completion reply, a failed rename, or even an aborted future/panic — must not leave that
/// file behind in the user's destination folder, so the cleanup lives in `Drop` rather than at
/// each `?`.
struct FtpTempFile {
    path: PathBuf,
    armed: bool,
}

impl FtpTempFile {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    /// Marks the file as successfully moved into place, so `Drop` leaves it alone.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for FtpTempFile {
    fn drop(&mut self) {
        if self.armed {
            self.armed = false;
            // `Drop` cannot await, and a single unlink next to the destination is cheap.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

struct FtpSession {
    reader: BufReader<TcpStream>,
    peer_ip: IpAddr,
}

impl FtpSession {
    async fn connect(
        vpath: &RemoteVirtualPath,
        creds: &RemoteCredentials,
        cancel: &CancellationToken,
    ) -> OnyxResult<Self> {
        let host = vpath.host.clone();
        let port = vpath.port;
        let stream = with_timeout_cancel(cancel, async {
            TcpStream::connect((host.as_str(), port))
                .await
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("FTP connect failed ({host}:{port}): {err}"),
                })
        })
        .await?;

        let peer_ip = stream
            .peer_addr()
            .map(|a| a.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));

        let mut session = Self {
            reader: BufReader::new(stream),
            peer_ip,
        };

        let (code, msg) = session.read_response(cancel).await?;
        if code / 100 != 2 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP greeting failed ({code}): {msg}"),
            });
        }

        let user = creds
            .username
            .as_deref()
            .or(vpath.username.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("anonymous");
        validate_ftp_line_arg(user, "username")?;

        let (u_code, u_msg) = session.command(&format!("USER {user}"), cancel).await?;
        if u_code == 331 {
            let pass = creds
                .password
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("onyx@localhost");
            validate_ftp_line_arg(pass, "password")?;
            let (p_code, p_msg) = session.command(&format!("PASS {pass}"), cancel).await?;
            if p_code / 100 != 2 {
                return Err(OnyxError::PermissionDenied {
                    path: vpath.to_path_buf(),
                });
            }
            let _ = p_msg;
        } else if u_code / 100 != 2 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP authentication failed ({u_code}): {u_msg}"),
            });
        }

        let _ = session.command("TYPE I", cancel).await?;
        Ok(session)
    }

    async fn write_line(&mut self, cmd: &str, cancel: &CancellationToken) -> OnyxResult<()> {
        validate_ftp_line_arg(cmd, "command")?;
        let line = format!("{cmd}\r\n");
        with_timeout_cancel(cancel, async {
            self.reader
                .get_mut()
                .write_all(line.as_bytes())
                .await
                .map_err(OnyxError::Io)
        })
        .await
    }

    async fn read_response(&mut self, cancel: &CancellationToken) -> OnyxResult<(u16, String)> {
        with_timeout_cancel(cancel, async {
            let mut first_line = String::new();
            let n = self.reader.read_line(&mut first_line).await?;
            if n == 0 {
                return Err(OnyxError::OperationFailed {
                    message: "FTP server closed control connection unexpectedly.".to_string(),
                });
            }
            let trimmed = first_line.trim_end_matches(&['\r', '\n'][..]);
            let code_str = trimmed.get(..3).unwrap_or("");
            let code: u16 = code_str.parse().map_err(|_| OnyxError::OperationFailed {
                message: format!("Malformed FTP reply: '{trimmed}'"),
            })?;
            let mut body = trimmed.get(4..).unwrap_or("").to_string();

            if trimmed.as_bytes().get(3) == Some(&b'-') {
                let end_prefix = format!("{code} ");
                loop {
                    let mut next = String::new();
                    let bytes = self.reader.read_line(&mut next).await?;
                    if bytes == 0 {
                        break;
                    }
                    let line_clean = next.trim_end_matches(&['\r', '\n'][..]);
                    body.push('\n');
                    body.push_str(line_clean);
                    if line_clean.starts_with(&end_prefix) {
                        break;
                    }
                }
            }
            Ok((code, body))
        })
        .await
    }

    async fn command(
        &mut self,
        cmd: &str,
        cancel: &CancellationToken,
    ) -> OnyxResult<(u16, String)> {
        self.write_line(cmd, cancel).await?;
        self.read_response(cancel).await
    }

    async fn cwd(&mut self, remote_dir: &str, cancel: &CancellationToken) -> OnyxResult<()> {
        let (code, msg) = self.command(&format!("CWD {remote_dir}"), cancel).await?;
        if code / 100 != 2 {
            return Err(OnyxError::NotFound {
                path: PathBuf::from(format!("{remote_dir} ({code}: {msg})")),
            });
        }
        Ok(())
    }

    async fn open_data_stream(&mut self, cancel: &CancellationToken) -> OnyxResult<TcpStream> {
        let (epsv_code, epsv_msg) = self.command("EPSV", cancel).await?;
        let data_addr = if epsv_code == 229
            && let Some(port) = parse_epsv_port(&epsv_msg)
        {
            SocketAddr::new(self.peer_ip, port)
        } else {
            let (pasv_code, pasv_msg) = self.command("PASV", cancel).await?;
            if pasv_code != 227 {
                return Err(OnyxError::OperationFailed {
                    message: format!(
                        "FTP server refused passive data mode ({pasv_code}): {pasv_msg}"
                    ),
                });
            }
            parse_pasv_addr(&pasv_msg, self.peer_ip).ok_or_else(|| OnyxError::OperationFailed {
                message: format!("Failed to parse FTP PASV endpoint from '{pasv_msg}'"),
            })?
        };

        with_timeout_cancel(cancel, async {
            TcpStream::connect(data_addr)
                .await
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("FTP data connection to {data_addr} failed: {err}"),
                })
        })
        .await
    }

    async fn list_dir(
        &mut self,
        vpath: &RemoteVirtualPath,
        cancel: &CancellationToken,
    ) -> OnyxResult<Vec<FileEntry>> {
        // Prefer RFC 3659 MLSD for unambiguous machine-readable metadata, fallback to CWD + LIST.
        let data = self.open_data_stream(cancel).await?;
        let (code, _msg) = self
            .command(&format!("MLSD {}", vpath.remote_path), cancel)
            .await?;

        if code / 100 == 1 {
            let text = read_data_string(data, cancel).await?;
            let (done_code, done_msg) = self.read_response(cancel).await?;
            if done_code / 100 != 2 {
                return Err(OnyxError::OperationFailed {
                    message: format!("FTP MLSD transfer failed ({done_code}): {done_msg}"),
                });
            }
            let entries = text
                .lines()
                .filter_map(|line| parse_mlsd_line(line, vpath))
                .collect();
            return Ok(entries);
        }
        drop(data);

        self.cwd(&vpath.remote_path, cancel).await?;
        let data = self.open_data_stream(cancel).await?;
        let (list_code, list_msg) = self.command("LIST", cancel).await?;
        if list_code / 100 != 1 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP LIST failed ({list_code}): {list_msg}"),
            });
        }
        let text = read_data_string(data, cancel).await?;
        let (done_code, done_msg) = self.read_response(cancel).await?;
        if done_code / 100 != 2 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP LIST completion failed ({done_code}): {done_msg}"),
            });
        }

        let entries = text
            .lines()
            .filter_map(|line| {
                parse_unix_list_line(line, vpath).or_else(|| parse_dos_list_line(line, vpath))
            })
            .collect();
        Ok(entries)
    }

    async fn download_file(
        &mut self,
        vpath: &RemoteVirtualPath,
        local_dest: &Path,
        cancel: &CancellationToken,
    ) -> OnyxResult<u64> {
        let mut data = self.open_data_stream(cancel).await?;
        let (code, msg) = self
            .command(&format!("RETR {}", vpath.remote_path), cancel)
            .await?;
        if code / 100 != 1 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP RETR failed ({code}): {msg}"),
            });
        }

        let parent = local_dest.parent().ok_or_else(|| OnyxError::InvalidPath {
            message: format!(
                "Download destination '{}' has no parent folder",
                local_dest.display()
            ),
        })?;
        tokio::fs::create_dir_all(parent).await?;
        let tmp_id = NEXT_DL_TMP_ID.fetch_add(1, Ordering::Relaxed);
        // Armed on construction: from here on every `?`, early return or dropped future deletes
        // the temp file unless the download reaches `disarm`.
        let mut temp = FtpTempFile::new(parent.join(format!(
            ".onyx_ftp_tmp_{}_{}",
            std::process::id(),
            tmp_id
        )));

        let copy_res: OnyxResult<u64> = async {
            let mut file = tokio::fs::File::create(temp.path()).await?;
            let mut total = 0u64;
            let mut buf = vec![0u8; IO_CHUNK_BYTES];
            loop {
                if cancel.is_cancelled() {
                    return Err(OnyxError::Cancelled);
                }
                let n = with_timeout_cancel(cancel, async {
                    data.read(&mut buf).await.map_err(OnyxError::Io)
                })
                .await?;
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n]).await?;
                total = total.saturating_add(n as u64);
            }
            file.flush().await?;
            file.sync_all().await?;
            Ok(total)
        }
        .await;

        let total_bytes = copy_res?;

        let (done_code, done_msg) = self.read_response(cancel).await?;
        if done_code / 100 != 2 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP download failed ({done_code}): {done_msg}"),
            });
        }

        if let Err(err) = tokio::fs::rename(temp.path(), local_dest).await {
            if tokio::fs::metadata(local_dest).await.is_ok() {
                let _ = tokio::fs::remove_file(local_dest).await;
                tokio::fs::rename(temp.path(), local_dest).await?;
            } else {
                return Err(OnyxError::Io(err));
            }
        }
        temp.disarm();
        Ok(total_bytes)
    }

    async fn upload_file(
        &mut self,
        local_src: &Path,
        dest_vpath: &RemoteVirtualPath,
        cancel: &CancellationToken,
    ) -> OnyxResult<u64> {
        let mut src = tokio::fs::File::open(local_src).await?;
        let mut data = self.open_data_stream(cancel).await?;
        let (code, msg) = self
            .command(&format!("STOR {}", dest_vpath.remote_path), cancel)
            .await?;
        if code / 100 != 1 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP STOR failed ({code}): {msg}"),
            });
        }

        let mut total = 0u64;
        let mut buf = vec![0u8; IO_CHUNK_BYTES];
        loop {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            let n = src.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            with_timeout_cancel(cancel, async {
                data.write_all(&buf[..n]).await.map_err(OnyxError::Io)
            })
            .await?;
            total = total.saturating_add(n as u64);
        }
        data.shutdown().await?;
        drop(data);

        let (done_code, done_msg) = self.read_response(cancel).await?;
        if done_code / 100 != 2 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP upload failed ({done_code}): {done_msg}"),
            });
        }
        Ok(total)
    }

    async fn create_dir(
        &mut self,
        remote_path: &str,
        cancel: &CancellationToken,
    ) -> OnyxResult<()> {
        let (code, msg) = self.command(&format!("MKD {remote_path}"), cancel).await?;
        if code / 100 != 2 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP MKD failed ({code}): {msg}"),
            });
        }
        Ok(())
    }

    async fn rename_entry(
        &mut self,
        from: &str,
        to: &str,
        cancel: &CancellationToken,
    ) -> OnyxResult<()> {
        let (c1, m1) = self.command(&format!("RNFR {from}"), cancel).await?;
        if c1 != 350 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP RNFR failed ({c1}): {m1}"),
            });
        }
        let (c2, m2) = self.command(&format!("RNTO {to}"), cancel).await?;
        if c2 / 100 != 2 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP RNTO failed ({c2}): {m2}"),
            });
        }
        Ok(())
    }

    async fn delete_entry(
        &mut self,
        remote_path: &str,
        is_dir: bool,
        cancel: &CancellationToken,
    ) -> OnyxResult<()> {
        let cmd = if is_dir {
            format!("RMD {remote_path}")
        } else {
            format!("DELE {remote_path}")
        };
        let (code, msg) = self.command(&cmd, cancel).await?;
        if code / 100 != 2 {
            return Err(OnyxError::OperationFailed {
                message: format!("FTP delete failed ({code}): {msg}"),
            });
        }
        Ok(())
    }

    async fn quit(mut self) -> OnyxResult<()> {
        let _ = self.write_line("QUIT", &CancellationToken::new()).await;
        Ok(())
    }
}

async fn read_data_string(mut stream: TcpStream, cancel: &CancellationToken) -> OnyxResult<String> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        let n = with_timeout_cancel(cancel, async {
            stream.read(&mut buf).await.map_err(OnyxError::Io)
        })
        .await?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

// ---- Windows OpenSSH SFTP Engine ----

fn sftp_executable() -> PathBuf {
    let sys_sftp = PathBuf::from(r"C:\Windows\System32\OpenSSH\sftp.exe");
    if sys_sftp.is_file() {
        sys_sftp
    } else {
        PathBuf::from("sftp.exe")
    }
}

/// Validates and double-quotes an argument for OpenSSH `sftp -b -` batch mode, blocking newline/NUL injection.
pub fn quote_sftp_arg(raw: &str) -> OnyxResult<String> {
    if raw.contains(['\r', '\n', '\0']) {
        return Err(OnyxError::InvalidPath {
            message: "Unsafe control characters rejected in SFTP path/argument.".to_string(),
        });
    }
    let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

fn run_sftp_batch_blocking(
    vpath: &RemoteVirtualPath,
    creds: &RemoteCredentials,
    batch_script: &str,
    cancel: &CancellationToken,
) -> OnyxResult<String> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }

    let exe = sftp_executable();
    let mut cmd = Command::new(&exe);
    cmd.args([
        "-b",
        "-",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-P",
    ])
    .arg(vpath.port.to_string());

    if let Some(key_path) = &creds.key_path
        && !key_path.as_os_str().is_empty()
    {
        cmd.arg("-i").arg(key_path);
    }

    let user_opt = creds
        .username
        .as_deref()
        .or(vpath.username.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target = match user_opt {
        Some(user) => format!("{user}@{}", vpath.host),
        None => vpath.host.clone(),
    };
    // An argument starting with `-` would be read by sftp as an option (e.g. `-oProxyCommand=`),
    // so a hostile host/user string could execute a local command. `--` ends option parsing and
    // this check rejects the shape outright.
    if target.starts_with('-') {
        return Err(OnyxError::InvalidPath {
            message: "SFTP host or user name must not start with '-'.".to_string(),
        });
    }
    cmd.arg("--")
        .arg(target)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|err| OnyxError::OperationFailed {
        message: format!("Failed to start OpenSSH sftp ({}): {err}", exe.display()),
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(batch_script.as_bytes());
        let _ = stdin.flush();
    }

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let (status, stdout_bytes, stderr_bytes) = std::thread::scope(|scope| {
        let out_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });
        let err_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + SFTP_EXEC_TIMEOUT;
        let wait_res = loop {
            if cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                break Err(OnyxError::Cancelled);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break Err(OnyxError::OperationFailed {
                    message: format!(
                        "OpenSSH sftp did not finish within {} minutes; the transfer was aborted.",
                        SFTP_EXEC_TIMEOUT.as_secs() / 60
                    ),
                });
            }
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(err) => break Err(OnyxError::Io(err)),
            }
        };

        let out = out_handle.join().unwrap_or_default();
        let err = err_handle.join().unwrap_or_default();
        (wait_res, out, err)
    });

    let status = status?;
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let hint = classify_sftp_error(stderr.trim(), status.code());
        return Err(OnyxError::OperationFailed { message: hint });
    }

    Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
}

fn classify_sftp_error(stderr: &str, exit_code: Option<i32>) -> String {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
    {
        "SFTP host key check failed — connect once via Windows Terminal (`ssh host`) to trust the server fingerprint."
            .to_string()
    } else if lower.contains("bad permissions") || lower.contains("unprotected private key") {
        "SSH private key permissions are too open — restrict file permissions to your Windows user only."
            .to_string()
    } else if lower.contains("permission denied") || lower.contains("authentication failed") {
        "SFTP authentication failed — verify your username, private key path, or Windows ssh-agent key."
            .to_string()
    } else if lower.contains("connection refused") {
        "SFTP connection refused — check that the SSH/SFTP service is running and the port is correct."
            .to_string()
    } else if lower.contains("timed out") {
        "SFTP connection timed out — verify host reachability, VPN, or firewall rules.".to_string()
    } else if lower.contains("could not resolve hostname") || lower.contains("no such host") {
        "SFTP host could not be resolved — check the hostname or IP address.".to_string()
    } else if lower.contains("no such file") || lower.contains("cannot stat") {
        "Remote path not found on SFTP server.".to_string()
    } else if stderr.is_empty() {
        match exit_code {
            Some(code) => format!("SFTP exited with status {code}"),
            None => "SFTP command failed".to_string(),
        }
    } else {
        format!("SFTP failed: {stderr}")
    }
}

async fn sftp_list_dir(
    vpath: &RemoteVirtualPath,
    creds: &RemoteCredentials,
    cancel: CancellationToken,
) -> OnyxResult<Vec<FileEntry>> {
    let script = format!("ls -la -- {}\n", quote_sftp_arg(&vpath.remote_path)?);
    let vpath_owned = vpath.clone();
    let creds_owned = creds.clone();
    let stdout = tokio::task::spawn_blocking(move || {
        run_sftp_batch_blocking(&vpath_owned, &creds_owned, &script, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("SFTP list task join failed: {err}"),
    })??;

    let entries = stdout
        .lines()
        .filter(|line| {
            let t = line.trim_start();
            !t.starts_with("sftp>") && !t.starts_with("total ")
        })
        .filter_map(|line| parse_unix_list_line(line, vpath))
        .collect();
    Ok(entries)
}

async fn sftp_download_file(
    vpath: &RemoteVirtualPath,
    local_dest: &Path,
    creds: &RemoteCredentials,
    cancel: CancellationToken,
) -> OnyxResult<u64> {
    let parent = local_dest.parent().ok_or_else(|| OnyxError::InvalidPath {
        message: format!(
            "Download destination '{}' has no parent folder",
            local_dest.display()
        ),
    })?;
    tokio::fs::create_dir_all(parent).await?;
    let tmp_id = NEXT_DL_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(".onyx_sftp_tmp_{}_{}", std::process::id(), tmp_id));
    let script = format!(
        "get -- {} {}\n",
        quote_sftp_arg(&vpath.remote_path)?,
        quote_sftp_arg(&normalize_display_path(&temp_path))?
    );
    let vpath_owned = vpath.clone();
    let creds_owned = creds.clone();
    let temp_clone = temp_path.clone();
    let res = tokio::task::spawn_blocking(move || {
        run_sftp_batch_blocking(&vpath_owned, &creds_owned, &script, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("SFTP download join failed: {err}"),
    })?;

    if let Err(err) = res {
        let _ = tokio::fs::remove_file(&temp_clone).await;
        return Err(err);
    }

    let len = tokio::fs::metadata(&temp_path).await?.len();
    if let Err(err) = tokio::fs::rename(&temp_path, local_dest).await {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(OnyxError::Io(err));
    }
    Ok(len)
}

fn sftp_upload_commands(
    local_src: &Path,
    destination: &str,
    staging_name: &str,
) -> OnyxResult<(String, String)> {
    let (parent, name) = destination
        .rsplit_once('/')
        .filter(|(_, name)| !name.is_empty())
        .ok_or_else(|| OnyxError::InvalidPath {
            message: format!("SFTP upload requires a destination filename: '{destination}'."),
        })?;
    let staged = quote_sftp_arg(&format!("{parent}/{staging_name}"))?;
    let local = quote_sftp_arg(&normalize_display_path(local_src))?;
    let destination = quote_sftp_arg(&format!("{parent}/{name}"))?;
    Ok((
        format!("put -- {local} {staged}\nrename -- {staged} {destination}\n"),
        format!("rm -- {staged}\n"),
    ))
}

enum SftpCleanupTarget {
    Remote {
        vpath: RemoteVirtualPath,
        creds: RemoteCredentials,
    },
    #[cfg(test)]
    Custom(Box<dyn FnOnce(&str) + Send>),
}

/// Ensures a remote SFTP upload staging file (`<parent>/.onyx-upload-...part`) is cleaned up
/// via best-effort `rm` if `put` or `rename` fails, is cancelled, or its future is dropped.
struct SftpStagingGuard {
    cleanup_script: String,
    target: Option<SftpCleanupTarget>,
}

impl SftpStagingGuard {
    fn new(vpath: RemoteVirtualPath, creds: RemoteCredentials, cleanup_script: String) -> Self {
        Self {
            cleanup_script,
            target: Some(SftpCleanupTarget::Remote { vpath, creds }),
        }
    }

    #[cfg(test)]
    fn with_cleanup<F>(cleanup_script: String, f: F) -> Self
    where
        F: FnOnce(&str) + Send + 'static,
    {
        Self {
            cleanup_script,
            target: Some(SftpCleanupTarget::Custom(Box::new(f))),
        }
    }

    fn disarm(&mut self) {
        self.target = None;
    }

    async fn cleanup_async(&mut self) {
        let Some(target) = self.target.take() else {
            return;
        };
        match target {
            SftpCleanupTarget::Remote { vpath, creds } => {
                let script = self.cleanup_script.clone();
                run_sftp_staging_cleanup_async(vpath, creds, script).await;
            }
            #[cfg(test)]
            SftpCleanupTarget::Custom(f) => {
                f(&self.cleanup_script);
            }
        }
    }
}

impl Drop for SftpStagingGuard {
    fn drop(&mut self) {
        let Some(target) = self.target.take() else {
            return;
        };
        let script = std::mem::take(&mut self.cleanup_script);
        match target {
            SftpCleanupTarget::Remote { vpath, creds } => {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        run_sftp_staging_cleanup_async(vpath, creds, script).await;
                    });
                } else {
                    std::thread::spawn(move || {
                        let cancel = CancellationToken::new();
                        let _ = run_sftp_batch_blocking(&vpath, &creds, &script, &cancel);
                    });
                }
            }
            #[cfg(test)]
            SftpCleanupTarget::Custom(f) => {
                f(&script);
            }
        }
    }
}

async fn run_sftp_staging_cleanup_async(
    vpath: RemoteVirtualPath,
    creds: RemoteCredentials,
    cleanup_script: String,
) {
    let cleanup_cancel = CancellationToken::new();
    let worker_cancel = cleanup_cancel.clone();
    let cleanup = tokio::task::spawn_blocking(move || {
        run_sftp_batch_blocking(&vpath, &creds, &cleanup_script, &worker_cancel)
    });
    if tokio::time::timeout(Duration::from_secs(5), cleanup)
        .await
        .is_err()
    {
        cleanup_cancel.cancel();
    }
}

async fn sftp_upload_file(
    local_src: &Path,
    dest_vpath: &RemoteVirtualPath,
    creds: &RemoteCredentials,
    cancel: CancellationToken,
) -> OnyxResult<u64> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }
    let len = tokio::fs::metadata(local_src).await?.len();
    let id = NEXT_SFTP_UPLOAD_ID.fetch_add(1, Ordering::Relaxed);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staging_name = format!(".onyx-upload-{}-{time}-{id}.part", std::process::id());
    let (script, clean_up) =
        sftp_upload_commands(local_src, &dest_vpath.remote_path, &staging_name)?;
    let mut staging_guard = SftpStagingGuard::new(dest_vpath.clone(), creds.clone(), clean_up);
    let vpath_owned = dest_vpath.clone();
    let creds_owned = creds.clone();
    let join_res = tokio::task::spawn_blocking(move || {
        run_sftp_batch_blocking(&vpath_owned, &creds_owned, &script, &cancel)
    })
    .await;
    let outcome = match join_res {
        Ok(res) => res,
        Err(err) => Err(OnyxError::OperationFailed {
            message: format!("SFTP upload join failed: {err}"),
        }),
    };
    if let Err(err) = outcome {
        staging_guard.cleanup_async().await;
        return Err(err);
    }
    staging_guard.disarm();
    Ok(len)
}

async fn sftp_create_dir(
    vpath: &RemoteVirtualPath,
    creds: &RemoteCredentials,
    cancel: CancellationToken,
) -> OnyxResult<()> {
    let script = format!("mkdir -- {}\n", quote_sftp_arg(&vpath.remote_path)?);
    let vpath_owned = vpath.clone();
    let creds_owned = creds.clone();
    tokio::task::spawn_blocking(move || {
        run_sftp_batch_blocking(&vpath_owned, &creds_owned, &script, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("SFTP mkdir join failed: {err}"),
    })??;
    Ok(())
}

async fn sftp_rename_entry(
    from: &RemoteVirtualPath,
    to: &RemoteVirtualPath,
    creds: &RemoteCredentials,
    cancel: CancellationToken,
) -> OnyxResult<()> {
    let script = format!(
        "rename -- {} {}\n",
        quote_sftp_arg(&from.remote_path)?,
        quote_sftp_arg(&to.remote_path)?
    );
    let vpath_owned = from.clone();
    let creds_owned = creds.clone();
    tokio::task::spawn_blocking(move || {
        run_sftp_batch_blocking(&vpath_owned, &creds_owned, &script, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("SFTP rename join failed: {err}"),
    })??;
    Ok(())
}

async fn sftp_delete_entry(
    vpath: &RemoteVirtualPath,
    is_dir: bool,
    creds: &RemoteCredentials,
    cancel: CancellationToken,
) -> OnyxResult<()> {
    let op = if is_dir { "rmdir" } else { "rm" };
    let script = format!("{op} -- {}\n", quote_sftp_arg(&vpath.remote_path)?);
    let vpath_owned = vpath.clone();
    let creds_owned = creds.clone();
    tokio::task::spawn_blocking(move || {
        run_sftp_batch_blocking(&vpath_owned, &creds_owned, &script, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("SFTP delete join failed: {err}"),
    })??;
    Ok(())
}

// ---- Protocol Parsers ----

/// Parses RFC 2428 `EPSV` port reply `(|||61234|)`.
#[must_use]
pub fn parse_epsv_port(reply: &str) -> Option<u16> {
    let start = reply.find("|||")?;
    let rest = &reply[start + 3..];
    let end = rest.find('|')?;
    let port: u16 = rest[..end].trim().parse().ok()?;
    (port > 0).then_some(port)
}

/// Chooses the peer address for the passive data connection.
///
/// RFC 959 forbids honouring a third-party address in a `PASV` reply: connecting wherever the
/// server points is an FTP-bounce / port-probe vector, since the control connection is the only
/// address we actually authenticated against. The control peer therefore wins whenever the
/// advertised IPv4 address is not literally the same address (an unspecified `0.0.0.0` counts
/// as "not the same", so it falls back too); a mismatch is logged at debug level.
fn select_pasv_ip(advertised: Ipv4Addr, control_peer: IpAddr) -> IpAddr {
    match control_peer {
        IpAddr::V4(peer) if peer == advertised => control_peer,
        IpAddr::V4(_) | IpAddr::V6(_) => {
            // An IPv6 control peer cannot be compared with an IPv4 advertisement at all, so it is
            // treated as a mismatch rather than trusted.
            debug!(
                advertised = %advertised,
                control_peer = %control_peer,
                "FTP PASV advertised a data address different from the control peer; using the control peer"
            );
            control_peer
        }
    }
}

/// Parses RFC 959 `PASV` endpoint `(h1,h2,h3,h4,p1,p2)`.
///
/// The IP in the reply is only used when it matches `control_peer`; otherwise — including an
/// unspecified `0.0.0.0` — the data connection goes to `control_peer`, see [`select_pasv_ip`].
#[must_use]
pub fn parse_pasv_addr(reply: &str, control_peer: IpAddr) -> Option<SocketAddr> {
    let open = reply.find('(')?;
    let close = reply[open + 1..].find(')')?;
    let inner = &reply[open + 1..open + 1 + close];
    let nums: Vec<u8> = inner
        .split(',')
        .map(|s| s.trim().parse::<u8>().ok())
        .collect::<Option<Vec<_>>>()?;
    if nums.len() != 6 {
        return None;
    }
    let ipv4 = Ipv4Addr::new(nums[0], nums[1], nums[2], nums[3]);
    let port = u16::from(nums[4]) * 256 + u16::from(nums[5]);
    if port == 0 {
        return None;
    }
    Some(SocketAddr::new(select_pasv_ip(ipv4, control_peer), port))
}

fn build_remote_entry(
    base: &RemoteVirtualPath,
    name: &str,
    kind: FileKind,
    size: u64,
    modified: Option<i64>,
) -> Option<FileEntry> {
    let clean = name.trim_matches(&['\r', '\n', '/'][..]);
    if clean.is_empty() || clean == "." || clean == ".." {
        return None;
    }
    let is_dir = kind == FileKind::Directory;
    let extension = if is_dir {
        None
    } else {
        Path::new(clean)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
    };
    let type_label = infer_type_label(kind, extension.as_deref());
    Some(FileEntry {
        path: base.join(clean).to_path_buf(),
        name: clean.to_string(),
        kind,
        size: if is_dir { 0 } else { size },
        extension,
        modified,
        created: None,
        attributes: FileAttributes::default(),
        type_label,
        is_symlink: kind == FileKind::Symlink,
        symlink_target: None,
    })
}

/// Parses an RFC 3659 `MLSD` fact line (e.g. `type=file;size=1024;modify=20251203093000; hello.txt`).
#[must_use]
pub fn parse_mlsd_line(line: &str, base: &RemoteVirtualPath) -> Option<FileEntry> {
    let clean = line.trim_end_matches(&['\r', '\n'][..]);
    let (facts, raw_name) = clean.split_once(' ')?;
    let mut kind = FileKind::File;
    let mut size = 0u64;
    let mut modified = None;

    for fact in facts.split(';').filter(|f| !f.is_empty()) {
        if let Some((k, v)) = fact.split_once('=') {
            match k.trim().to_ascii_lowercase().as_str() {
                "type" => match v.trim().to_ascii_lowercase().as_str() {
                    "dir" | "cdir" | "pdir" => {
                        if v.eq_ignore_ascii_case("dir") {
                            kind = FileKind::Directory;
                        } else {
                            return None;
                        }
                    }
                    "os.unix=symlink" => kind = FileKind::Symlink,
                    _ => {}
                },
                "size" => {
                    size = v.trim().parse().unwrap_or(0);
                }
                "modify" => {
                    modified = parse_mlsd_timestamp(v.trim());
                }
                _ => {}
            }
        }
    }

    build_remote_entry(base, raw_name, kind, size, modified)
}

fn parse_mlsd_timestamp(raw: &str) -> Option<i64> {
    if raw.len() < 14 {
        return None;
    }
    let y: i32 = raw.get(0..4)?.parse().ok()?;
    let m: u32 = raw.get(4..6)?.parse().ok()?;
    let d: u32 = raw.get(6..8)?.parse().ok()?;
    let hh: u32 = raw.get(8..10)?.parse().ok()?;
    let mm: u32 = raw.get(10..12)?.parse().ok()?;
    let ss: u32 = raw.get(12..14)?.parse().ok()?;
    let date = NaiveDate::from_ymd_opt(y, m, d)?;
    let time = NaiveTime::from_hms_opt(hh, mm, ss)?;
    Some(NaiveDateTime::new(date, time).and_utc().timestamp())
}

/// Parses Unix `ls -l` / FTP `LIST` / OpenSSH `sftp ls -la` lines.
#[must_use]
pub fn parse_unix_list_line(line: &str, base: &RemoteVirtualPath) -> Option<FileEntry> {
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    if trimmed.is_empty() || trimmed.starts_with("total ") {
        return None;
    }
    let mut spans: Vec<(usize, usize)> = Vec::with_capacity(8);
    let mut in_tok = false;
    let mut start = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_ascii_whitespace() {
            if in_tok {
                spans.push((start, idx));
                in_tok = false;
                if spans.len() == 8 {
                    break;
                }
            }
        } else if !in_tok {
            in_tok = true;
            start = idx;
        }
    }
    if in_tok && spans.len() < 8 {
        spans.push((start, trimmed.len()));
    }
    if spans.len() < 8 {
        return None;
    }

    let mode = &trimmed[spans[0].0..spans[0].1];
    let first_ch = mode.chars().next()?;
    let kind = match first_ch {
        'd' => FileKind::Directory,
        'l' => FileKind::Symlink,
        '-' => FileKind::File,
        _ => return None,
    };
    let size: u64 = trimmed[spans[4].0..spans[4].1].parse().ok()?;
    let modified = parse_unix_ls_date(
        &trimmed[spans[5].0..spans[5].1],
        &trimmed[spans[6].0..spans[6].1],
        &trimmed[spans[7].0..spans[7].1],
    );

    let after = spans[7].1;
    let raw_tail = if trimmed.as_bytes().get(after) == Some(&b' ') {
        &trimmed[after + 1..]
    } else {
        trimmed[after..].trim_start()
    };
    let name = if kind == FileKind::Symlink {
        raw_tail.split(" -> ").next().unwrap_or(raw_tail)
    } else {
        raw_tail
    };
    build_remote_entry(base, name, kind, size, modified)
}

fn month_abbr_to_num(mon: &str) -> Option<u32> {
    match mon.trim().to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" | "mär" => Some(3),
        "apr" => Some(4),
        "may" | "mai" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" | "okt" => Some(10),
        "nov" => Some(11),
        "dec" | "dez" => Some(12),
        _ => None,
    }
}

/// Clock skew tolerated before a timestamped `ls` entry counts as "in the future".
///
/// `ls` only prints a time (instead of a year) for entries within roughly the last six
/// months, so such an entry is never meaningfully ahead of `now`; a day of slack absorbs
/// servers whose clocks run slightly fast without misdating genuinely recent files.
const UNIX_LS_FUTURE_GRACE_SECS: i64 = 24 * 60 * 60;

fn parse_unix_ls_date(mon: &str, day: &str, year_or_time: &str) -> Option<i64> {
    parse_unix_ls_date_at(mon, day, year_or_time, Utc::now())
}

/// Resolves an `ls` date field against an explicit `now`, which makes the year rollover
/// testable. See [`parse_unix_ls_date`] for the `now = Utc::now()` entry point.
fn parse_unix_ls_date_at(
    mon: &str,
    day: &str,
    year_or_time: &str,
    now: DateTime<Utc>,
) -> Option<i64> {
    let month = month_abbr_to_num(mon)?;
    let day_num: u32 = day.trim_end_matches('.').parse().ok()?;
    if let Some((hh_s, mm_s)) = year_or_time.split_once(':') {
        let hh: u32 = hh_s.parse().ok()?;
        let mm: u32 = mm_s.parse().ok()?;
        let time = NaiveTime::from_hms_opt(hh, mm, 0)?;
        let now_ts = now.timestamp();
        let monthday = |year: i32| {
            NaiveDate::from_ymd_opt(year, month, day_num)
                .map(|date| NaiveDateTime::new(date, time).and_utc().timestamp())
        };
        // No year in the listing: take the most recent past occurrence. Around New Year a
        // December entry seen in January therefore belongs to the *previous* year.
        let ts = match monthday(now.year()) {
            Some(ts) if ts <= now_ts.saturating_add(UNIX_LS_FUTURE_GRACE_SECS) => ts,
            // Either the date is ahead of `now` (a January listing of a December entry, or a
            // server clock slightly fast) or it cannot exist in `now.year()` (February 29th).
            _ => monthday(now.year() - 1)?,
        };
        Some(ts)
    } else {
        let year: i32 = year_or_time.parse().ok()?;
        let date = NaiveDate::from_ymd_opt(year, month, day_num)?;
        let time = NaiveTime::from_hms_opt(0, 0, 0)?;
        Some(NaiveDateTime::new(date, time).and_utc().timestamp())
    }
}

/// Advances `from` past ASCII whitespace in `s` and returns the new index.
fn skip_whitespace(s: &str, from: usize) -> usize {
    let bytes = s.as_bytes();
    let mut idx = from.min(bytes.len());
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    idx
}

/// Returns the whitespace-delimited field starting at or after `from`, together with its
/// byte range, so a caller can continue scanning after it.
fn next_field(s: &str, from: usize) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    let start = skip_whitespace(s, from);
    if start >= bytes.len() {
        return None;
    }
    let mut end = start;
    while end < bytes.len() && !bytes[end].is_ascii_whitespace() {
        end += 1;
    }
    Some((&s[start..end], end))
}

/// Parses DOS/IIS FTP `LIST` lines (`12-03-25  08:42AM       <DIR>          logs` or size).
///
/// The name is whatever follows the third field (date, time, size-or-`<DIR>`), found by
/// walking those fields left to right. Searching for the size text instead would match
/// digits inside the time (`08:42AM` contains `42`) and corrupt the parsed name.
#[must_use]
pub fn parse_dos_list_line(line: &str, base: &RemoteVirtualPath) -> Option<FileEntry> {
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    let (date_s, after_date) = next_field(trimmed, 0)?;
    let (_time_s, after_time) = next_field(trimmed, after_date)?;
    let (size_or_dir, after_size) = next_field(trimmed, after_time)?;
    if !date_s.contains('-') && !date_s.contains('/') {
        return None;
    }

    let (kind, size) = if size_or_dir.eq_ignore_ascii_case("<DIR>") {
        (FileKind::Directory, 0)
    } else {
        (FileKind::File, size_or_dir.parse::<u64>().ok()?)
    };

    let name = &trimmed[skip_whitespace(trimmed, after_size)..];
    build_remote_entry(base, name, kind, size, None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::net::TcpListener;

    #[test]
    fn parses_epsv_pasv_mlsd_unix_dos_and_sanitizes_sftp() {
        assert_eq!(
            parse_epsv_port("Entering Extended Passive Mode (|||54321|)"),
            Some(54321)
        );
        assert_eq!(
            parse_pasv_addr(
                "227 Entering Passive Mode (127,0,0,1,19,137).",
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            ),
            Some(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
                5001
            ))
        );
        assert_eq!(
            parse_pasv_addr("227 (0,0,0,0,4,0)", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))),
            Some(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
                1024
            ))
        );

        let base = RemoteVirtualPath::parse_str("ftp://files.local/pub").unwrap();
        let mlsd = parse_mlsd_line(
            "type=file;size=2048;modify=20251203121500; release notes.txt",
            &base,
        )
        .unwrap();
        assert_eq!(mlsd.name, "release notes.txt");
        assert_eq!(mlsd.size, 2048);
        assert!(!mlsd.is_dir());
        assert_eq!(
            mlsd.path,
            PathBuf::from("ftp://files.local/pub/release notes.txt")
        );

        let unix = parse_unix_list_line(
            "drwxr-xr-x 2 root root 4096 Dec 03 10:30 build output",
            &base,
        )
        .unwrap();
        assert_eq!(unix.name, "build output");
        assert!(unix.is_dir());

        let dos = parse_dos_list_line("12-03-25  08:42AM       <DIR>          archive data", &base)
            .unwrap();
        assert_eq!(dos.name, "archive data");
        assert!(dos.is_dir());

        assert!(quote_sftp_arg("/safe/path \"test\"").is_ok());
        assert!(quote_sftp_arg("/bad\n!rm -rf").is_err());

        let creds = RemoteCredentials {
            username: Some("alice".to_string()),
            password: Some("s3cr3t".to_string()),
            key_path: None,
        };
        let dbg = format!("{creds:?}");
        assert!(!dbg.contains("s3cr3t"));
        assert!(dbg.contains("<redacted>"));
    }

    #[tokio::test]
    async fn loopback_ftp_server_roundtrips_list_download_upload_mkdir_rename_delete() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let uploaded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let commands = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let uploaded_srv = std::sync::Arc::clone(&uploaded);
        let cmds_srv = std::sync::Arc::clone(&commands);

        let srv = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                let up = std::sync::Arc::clone(&uploaded_srv);
                let cmds = std::sync::Arc::clone(&cmds_srv);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(sock);
                    let _ = reader
                        .get_mut()
                        .write_all(b"220 Onyx Test FTP Ready\r\n")
                        .await;
                    let mut data_listener: Option<TcpListener> = None;

                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        let clean = line.trim_end_matches(&['\r', '\n'][..]).to_string();
                        cmds.lock().unwrap().push(clean.clone());
                        let upper = clean.to_ascii_uppercase();

                        if upper.starts_with("USER ") {
                            let _ = reader
                                .get_mut()
                                .write_all(b"331 Password required\r\n")
                                .await;
                        } else if upper.starts_with("PASS ") {
                            let _ = reader.get_mut().write_all(b"230 Logged in\r\n").await;
                        } else if upper.starts_with("TYPE ")
                            || upper.starts_with("CWD ")
                            || upper.starts_with("RNTO ")
                            || upper.starts_with("DELE ")
                            || upper.starts_with("RMD ")
                        {
                            let _ = reader.get_mut().write_all(b"250 OK\r\n").await;
                        } else if upper.starts_with("MKD ") {
                            let _ = reader.get_mut().write_all(b"257 Created\r\n").await;
                        } else if upper.starts_with("RNFR ") {
                            let _ = reader.get_mut().write_all(b"350 Ready\r\n").await;
                        } else if upper == "EPSV" {
                            let dl = TcpListener::bind("127.0.0.1:0").await.unwrap();
                            let dport = dl.local_addr().unwrap().port();
                            data_listener = Some(dl);
                            let msg =
                                format!("229 Entering Extended Passive Mode (|||{dport}|)\r\n");
                            let _ = reader.get_mut().write_all(msg.as_bytes()).await;
                        } else if upper.starts_with("MLSD") {
                            let _ = reader.get_mut().write_all(b"150 Opening MLSD\r\n").await;
                            if let Some(dl) = data_listener.take() {
                                let (mut ds, _) = dl.accept().await.unwrap();
                                let listing = "type=dir;modify=20251203120000; src\r\ntype=file;size=11;modify=20251203120000; hello.txt\r\n";
                                let _ = ds.write_all(listing.as_bytes()).await;
                                let _ = ds.shutdown().await;
                            }
                            let _ = reader
                                .get_mut()
                                .write_all(b"226 Transfer complete\r\n")
                                .await;
                        } else if upper.starts_with("RETR ") {
                            let _ = reader.get_mut().write_all(b"150 Opening RETR\r\n").await;
                            if let Some(dl) = data_listener.take() {
                                let (mut ds, _) = dl.accept().await.unwrap();
                                let _ = ds.write_all(b"hello onyx!").await;
                                let _ = ds.shutdown().await;
                            }
                            let _ = reader
                                .get_mut()
                                .write_all(b"226 Transfer complete\r\n")
                                .await;
                        } else if upper.starts_with("STOR ") {
                            let _ = reader.get_mut().write_all(b"150 Opening STOR\r\n").await;
                            if let Some(dl) = data_listener.take() {
                                let (mut ds, _) = dl.accept().await.unwrap();
                                let mut buf = Vec::new();
                                let _ = ds.read_to_end(&mut buf).await;
                                *up.lock().unwrap() = buf;
                            }
                            let _ = reader
                                .get_mut()
                                .write_all(b"226 Transfer complete\r\n")
                                .await;
                        } else if upper == "QUIT" {
                            let _ = reader.get_mut().write_all(b"221 Bye\r\n").await;
                            break;
                        } else {
                            let _ = reader.get_mut().write_all(b"500 Unknown\r\n").await;
                        }
                    }
                });
            }
        });

        let base = RemoteVirtualPath::new(
            RemoteProtocol::Ftp,
            Some("dev".to_string()),
            "127.0.0.1",
            Some(port),
            "/",
        )
        .unwrap();
        let creds = RemoteCredentials {
            username: Some("dev".to_string()),
            password: Some("pass".to_string()),
            key_path: None,
        };

        RemoteClient::test_connection(&base, &creds, CancellationToken::new())
            .await
            .unwrap();

        let entries = RemoteClient::list_dir(&base, &creds, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e.name == "src" && e.is_dir()));
        assert!(
            entries
                .iter()
                .any(|e| e.name == "hello.txt" && e.size == 11)
        );

        let temp = tempfile::TempDir::new().unwrap();
        let dl_path = temp.path().join("hello.txt");
        let n_dl = RemoteClient::download_file(
            &base.join("hello.txt"),
            &dl_path,
            &creds,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(n_dl, 11);
        assert_eq!(std::fs::read(&dl_path).unwrap(), b"hello onyx!");

        let src_up = temp.path().join("upload.bin");
        std::fs::write(&src_up, b"upload payload").unwrap();
        let n_up = RemoteClient::upload_file(
            &src_up,
            &base.join("upload.bin"),
            &creds,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(n_up, 14);
        assert_eq!(&*uploaded.lock().unwrap(), b"upload payload");

        RemoteClient::create_dir(&base.join("newdir"), &creds, CancellationToken::new())
            .await
            .unwrap();
        RemoteClient::rename_entry(
            &base.join("hello.txt"),
            &base.join("hi.txt"),
            &creds,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        RemoteClient::delete_entry(
            &base.join("hi.txt"),
            false,
            &creds,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let recorded = commands.lock().unwrap().clone();
        assert!(recorded.iter().any(|c| c == "MKD /newdir"));
        assert!(recorded.iter().any(|c| c == "RNFR /hello.txt"));
        assert!(recorded.iter().any(|c| c == "RNTO /hi.txt"));
        assert!(recorded.iter().any(|c| c == "DELE /hi.txt"));

        srv.abort();
    }

    #[test]
    fn classify_sftp_error_maps_common_openssh_failures() {
        assert!(
            classify_sftp_error("Host key verification failed.", Some(255))
                .contains("host key check failed")
        );
        assert!(
            classify_sftp_error(
                "WARNING: UNPROTECTED PRIVATE KEY FILE! bad permissions",
                Some(255)
            )
            .contains("permissions are too open")
        );
        assert!(
            classify_sftp_error("Permission denied (publickey).", Some(255))
                .contains("authentication failed")
        );
        assert!(
            classify_sftp_error(
                "ssh: connect to host example port 22: Connection refused",
                Some(255)
            )
            .contains("connection refused")
        );
        assert!(
            classify_sftp_error(
                "ssh: connect to host example: Connection timed out",
                Some(255)
            )
            .contains("timed out")
        );
        assert!(
            classify_sftp_error("ssh: Could not resolve hostname bad.host", Some(255))
                .contains("could not be resolved")
        );
        assert!(
            classify_sftp_error("stat remote: No such file or directory", Some(1))
                .contains("Remote path not found")
        );
    }

    #[test]
    fn sftp_upload_stages_next_to_target_and_only_cleans_up_the_staged_name() {
        let local = Path::new("source file.txt");
        let (upload, cleanup) =
            sftp_upload_commands(local, "/folder/final file.txt", ".onyx-upload-test.part")
                .unwrap();
        assert_eq!(
            upload,
            "put -- \"source file.txt\" \"/folder/.onyx-upload-test.part\"\nrename -- \"/folder/.onyx-upload-test.part\" \"/folder/final file.txt\"\n"
        );
        assert_eq!(cleanup, "rm -- \"/folder/.onyx-upload-test.part\"\n");
        assert!(sftp_upload_commands(local, "/", ".onyx-upload-test.part").is_err());
    }

    #[test]
    fn dos_list_name_starts_after_the_date_time_and_size_fields() {
        let base = RemoteVirtualPath::parse_str("ftp://files.local/pub").unwrap();

        // `42` also occurs inside the time `08:42AM`, so the name must come from field positions.
        let file = parse_dos_list_line("12-03-25  08:42AM   42 index.html", &base).unwrap();
        assert_eq!(file.name, "index.html");
        assert_eq!(file.size, 42);
        assert!(!file.is_dir());

        let dir =
            parse_dos_list_line("12-03-25  08:42AM       <DIR>          logs", &base).unwrap();
        assert_eq!(dir.name, "logs");
        assert!(dir.is_dir());
        assert_eq!(dir.size, 0);

        let spaced = parse_dos_list_line(
            "12-03-25  08:42AM   1048576 quarterly report 2025.txt",
            &base,
        )
        .unwrap();
        assert_eq!(spaced.name, "quarterly report 2025.txt");
        assert_eq!(spaced.size, 1_048_576);

        // A name that repeats the size text still starts after the size field.
        let repeated = parse_dos_list_line("12-03-25  08:42AM   42 42 copy.txt", &base).unwrap();
        assert_eq!(repeated.name, "42 copy.txt");

        // A line without the full date/time/size triple is rejected rather than misparsed.
        assert!(parse_dos_list_line("12-03-25  08:42AM", &base).is_none());
        assert!(parse_dos_list_line("total 12 08:42AM nope", &base).is_none());
    }

    #[test]
    fn unix_ls_date_without_a_year_resolves_to_the_most_recent_past_occurrence() {
        let at = |y: i32, m: u32, d: u32, hh: u32, mm: u32| {
            NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .and_hms_opt(hh, mm, 0)
                .unwrap()
                .and_utc()
                .timestamp()
        };
        let now = NaiveDate::from_ymd_opt(2026, 1, 2)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap()
            .and_utc();

        // Early January: December entries belong to the previous year, not the current one.
        assert_eq!(
            parse_unix_ls_date_at("Dec", "31", "23:30", now),
            Some(at(2025, 12, 31, 23, 30))
        );
        assert_eq!(
            parse_unix_ls_date_at("Dec", "3", "10:30", now),
            Some(at(2025, 12, 3, 10, 30))
        );
        // Yesterday and today stay in the current year.
        assert_eq!(
            parse_unix_ls_date_at("Jan", "1", "08:00", now),
            Some(at(2026, 1, 1, 8, 0))
        );
        assert_eq!(
            parse_unix_ls_date_at("Jan", "2", "09:00", now),
            Some(at(2026, 1, 2, 9, 0))
        );
        // Later in the year a same-day entry is not rolled back a year.
        let june = NaiveDate::from_ymd_opt(2026, 6, 15)
            .unwrap()
            .and_hms_opt(11, 0, 0)
            .unwrap()
            .and_utc();
        assert_eq!(
            parse_unix_ls_date_at("Jun", "15", "10:00", june),
            Some(at(2026, 6, 15, 10, 0))
        );
        // A leap day resolves against the year that actually has one.
        let after_leap_year = NaiveDate::from_ymd_opt(2025, 1, 10)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc();
        assert_eq!(
            parse_unix_ls_date_at("Feb", "29", "10:00", after_leap_year),
            Some(at(2024, 2, 29, 10, 0))
        );
        // Explicit years are reported as written.
        assert_eq!(
            parse_unix_ls_date_at("Dec", "31", "2024", now),
            Some(at(2024, 12, 31, 0, 0))
        );
    }

    #[test]
    fn pasv_data_address_falls_back_to_the_control_peer_on_mismatch() {
        let peer = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5));

        // Advertised address equals the control peer: it is used as-is.
        assert_eq!(select_pasv_ip(Ipv4Addr::new(10, 0, 0, 5), peer), peer);
        // A third-party address would let the server bounce the transfer elsewhere.
        assert_eq!(select_pasv_ip(Ipv4Addr::new(203, 0, 113, 9), peer), peer);
        // Unspecified addresses are not an address match either.
        assert_eq!(select_pasv_ip(Ipv4Addr::UNSPECIFIED, peer), peer);
        // An IPv6 control peer cannot be compared with an IPv4 advertisement.
        let v6_peer = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
        assert_eq!(select_pasv_ip(Ipv4Addr::new(10, 0, 0, 5), v6_peer), v6_peer);

        // The port still comes from the reply, only the address is pinned to the control peer.
        assert_eq!(
            parse_pasv_addr("227 Entering Passive Mode (203,0,113,9,19,137).", peer),
            Some(SocketAddr::new(peer, 5001))
        );
    }

    #[test]
    fn ftp_temp_file_is_removed_unless_the_download_completed() {
        let dir = TempDir::new().unwrap();

        let abandoned = dir.path().join(".onyx_ftp_tmp_7_1");
        std::fs::write(&abandoned, b"partial").unwrap();
        {
            let guard = FtpTempFile::new(abandoned.clone());
            assert_eq!(guard.path(), abandoned.as_path());
        }
        assert!(
            !abandoned.exists(),
            "a dropped download must not leave its temp file behind"
        );

        let completed = dir.path().join(".onyx_ftp_tmp_7_2");
        std::fs::write(&completed, b"complete").unwrap();
        {
            let mut guard = FtpTempFile::new(completed.clone());
            guard.disarm();
        }
        assert!(
            completed.exists(),
            "a temp file renamed into place is left alone"
        );
    }

    #[tokio::test]
    async fn sftp_staging_guard_runs_rm_cleanup_on_failure_cancel_or_drop_unless_disarmed() {
        let (_, cleanup_cmd) = sftp_upload_commands(
            Path::new("local.txt"),
            "/remote/target.txt",
            ".onyx-upload-test.part",
        )
        .unwrap();

        // 1. Dropped without disarming (e.g. outer future cancelled mid-transfer): runs cleanup once.
        let cleaned = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        {
            let recorded = std::sync::Arc::clone(&cleaned);
            let _guard = SftpStagingGuard::with_cleanup(cleanup_cmd.clone(), move |script| {
                recorded.lock().unwrap().push(script.to_string());
            });
        }
        assert_eq!(cleaned.lock().unwrap().as_slice(), &[cleanup_cmd.as_str()]);

        // 2. Explicit async cleanup on failure/cancel runs once, and subsequent Drop is a no-op.
        let cleaned_async = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        {
            let recorded = std::sync::Arc::clone(&cleaned_async);
            let mut guard = SftpStagingGuard::with_cleanup(cleanup_cmd.clone(), move |script| {
                recorded.lock().unwrap().push(script.to_string());
            });
            guard.cleanup_async().await;
            drop(guard);
        }
        assert_eq!(
            cleaned_async.lock().unwrap().as_slice(),
            &[cleanup_cmd.as_str()]
        );

        // 3. Disarmed after successful put + rename: never runs cleanup.
        let disarmed_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        {
            let recorded = std::sync::Arc::clone(&disarmed_calls);
            let mut guard = SftpStagingGuard::with_cleanup(cleanup_cmd, move |script| {
                recorded.lock().unwrap().push(script.to_string());
            });
            guard.disarm();
        }
        assert!(disarmed_calls.lock().unwrap().is_empty());
    }
}
