//! Non-blocking remote virtual filesystem client for `ftp://` (RFC 959 async TCP)
//! and `sftp://` (Windows OpenSSH `sftp.exe` in batch mode with `CREATE_NO_WINDOW`).

use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, Utc};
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
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

const IO_CHUNK_BYTES: usize = 64 * 1024;
const REMOTE_TIMEOUT: Duration = Duration::from_secs(12);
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
        let temp_path = parent.join(format!(".onyx_ftp_tmp_{}_{}", std::process::id(), tmp_id));

        let copy_res: OnyxResult<u64> = async {
            let mut file = tokio::fs::File::create(&temp_path).await?;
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

        let total_bytes = match copy_res {
            Ok(b) => b,
            Err(err) => {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err(err);
            }
        };

        let (done_code, done_msg) = self.read_response(cancel).await?;
        if done_code / 100 != 2 {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(OnyxError::OperationFailed {
                message: format!("FTP download failed ({done_code}): {done_msg}"),
            });
        }

        if let Err(err) = tokio::fs::rename(&temp_path, local_dest).await {
            if tokio::fs::metadata(local_dest).await.is_ok() {
                let _ = tokio::fs::remove_file(local_dest).await;
                tokio::fs::rename(&temp_path, local_dest).await?;
            } else {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err(OnyxError::Io(err));
            }
        }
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
    cmd.arg(target)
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

        let wait_res = loop {
            if cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                break Err(OnyxError::Cancelled);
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

async fn sftp_upload_file(
    local_src: &Path,
    dest_vpath: &RemoteVirtualPath,
    creds: &RemoteCredentials,
    cancel: CancellationToken,
) -> OnyxResult<u64> {
    let len = tokio::fs::metadata(local_src).await?.len();
    let id = NEXT_SFTP_UPLOAD_ID.fetch_add(1, Ordering::Relaxed);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staging_name = format!(".onyx-upload-{}-{time}-{id}.part", std::process::id());
    let (script, clean_up) =
        sftp_upload_commands(local_src, &dest_vpath.remote_path, &staging_name)?;
    let vpath_owned = dest_vpath.clone();
    let creds_owned = creds.clone();
    let result = tokio::task::spawn_blocking(move || {
        run_sftp_batch_blocking(&vpath_owned, &creds_owned, &script, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("SFTP upload join failed: {err}"),
    })?;
    if let Err(err) = result {
        let cleanup_cancel = CancellationToken::new();
        let worker_cancel = cleanup_cancel.clone();
        let vpath = dest_vpath.clone();
        let creds = creds.clone();
        let cleanup = tokio::task::spawn_blocking(move || {
            run_sftp_batch_blocking(&vpath, &creds, &clean_up, &worker_cancel)
        });
        if tokio::time::timeout(Duration::from_secs(3), cleanup)
            .await
            .is_err()
        {
            cleanup_cancel.cancel();
        }
        return Err(err);
    }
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

/// Parses RFC 959 `PASV` endpoint `(h1,h2,h3,h4,p1,p2)`, falling back to `fallback_ip`
/// if the server advertises an unspecified `0.0.0.0` address.
#[must_use]
pub fn parse_pasv_addr(reply: &str, fallback_ip: IpAddr) -> Option<SocketAddr> {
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
    let ip = if ipv4.is_unspecified() {
        fallback_ip
    } else {
        IpAddr::V4(ipv4)
    };
    Some(SocketAddr::new(ip, port))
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

fn parse_unix_ls_date(mon: &str, day: &str, year_or_time: &str) -> Option<i64> {
    let month = month_abbr_to_num(mon)?;
    let day_num: u32 = day.trim_end_matches('.').parse().ok()?;
    if let Some((hh_s, mm_s)) = year_or_time.split_once(':') {
        let hh: u32 = hh_s.parse().ok()?;
        let mm: u32 = mm_s.parse().ok()?;
        let year = Utc::now().year();
        let date = NaiveDate::from_ymd_opt(year, month, day_num)?;
        let time = NaiveTime::from_hms_opt(hh, mm, 0)?;
        Some(NaiveDateTime::new(date, time).and_utc().timestamp())
    } else {
        let year: i32 = year_or_time.parse().ok()?;
        let date = NaiveDate::from_ymd_opt(year, month, day_num)?;
        let time = NaiveTime::from_hms_opt(0, 0, 0)?;
        Some(NaiveDateTime::new(date, time).and_utc().timestamp())
    }
}

/// Parses DOS/IIS FTP `LIST` lines (`12-03-25  08:42AM       <DIR>          logs` or size).
#[must_use]
pub fn parse_dos_list_line(line: &str, base: &RemoteVirtualPath) -> Option<FileEntry> {
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    let mut parts = trimmed.split_whitespace();
    let date_s = parts.next()?;
    let _time_s = parts.next()?;
    let size_or_dir = parts.next()?;
    if !date_s.contains('-') && !date_s.contains('/') {
        return None;
    }

    let (kind, size) = if size_or_dir.eq_ignore_ascii_case("<DIR>") {
        (FileKind::Directory, 0)
    } else {
        (FileKind::File, size_or_dir.parse::<u64>().ok()?)
    };

    let marker_idx = trimmed.find(size_or_dir)? + size_or_dir.len();
    let name = trimmed[marker_idx..].trim_start();
    build_remote_entry(base, name, kind, size, None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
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
}
