use crate::backup::backend::{normalize_rel, BackupBackend};
use crate::storage::db::BackupTargetRecord;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Pure-Rust, zero-external-dependency RFC 959 FTP client supporting:
/// - Binary mode (`TYPE I`) & UTF-8 (`OPTS UTF8 ON`) for Chinese filenames
/// - Passive (`PASV`) + Extended Passive (`EPSV`) with automatic NAT IP fallback
/// - Streaming 256 KiB chunked `STOR` / `RETR` (handles multi-GB 4K videos in constant RAM)
/// - Recursive directory creation with caching + clean cancellation support
pub struct FtpBackend {
    host: String,
    port: u16,
    user: String,
    pass: String,
    base_dir: String,
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    peer_ip: IpAddr,
    created_dirs: HashSet<String>,
}

impl FtpBackend {
    pub fn connect(target: &BackupTargetRecord) -> Result<Self> {
        let host = target
            .ftp_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("FTP 服务器地址不能为空"))?
            .to_string();
        let port = target.ftp_port.clamp(1, 65535) as u16;
        let user = target
            .ftp_user
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("anonymous")
            .to_string();
        let pass = target.ftp_pass.clone().unwrap_or_default();
        let base_dir = format!("/{}", normalize_rel(&target.remote_path));

        let (reader, writer, peer_ip) = Self::open_control(&host, port, &user, &pass)?;
        Ok(Self {
            host,
            port,
            user,
            pass,
            base_dir,
            reader,
            writer,
            peer_ip,
            created_dirs: HashSet::new(),
        })
    }

    fn open_control(
        host: &str,
        port: u16,
        user: &str,
        pass: &str,
    ) -> Result<(BufReader<TcpStream>, TcpStream, IpAddr)> {
        let addrs: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .with_context(|| format!("无法解析 FTP 地址 {host}:{port}"))?
            .collect();
        let addr = *addrs
            .first()
            .ok_or_else(|| anyhow::anyhow!("未能解析到有效 IP: {host}:{port}"))?;

        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(15))
            .with_context(|| format!("连接 FTP 服务器 {host}:{port} 失败"))?;
        stream.set_read_timeout(Some(Duration::from_secs(45)))?;
        stream.set_write_timeout(Some(Duration::from_secs(45)))?;
        let peer_ip = stream.peer_addr()?.ip();
        let writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        let mut wr = writer.try_clone()?;

        let (code, msg) = read_reply(&mut reader)?;
        if code != 220 {
            anyhow::bail!("FTP 欢迎握手异常 ({code}): {msg}");
        }

        let (c_user, m_user) = send_cmd_raw(&mut wr, &mut reader, &format!("USER {user}"))?;
        if c_user == 331 {
            let (c_pass, m_pass) = send_cmd_raw(&mut wr, &mut reader, &format!("PASS {pass}"))?;
            if c_pass != 230 && c_pass != 202 {
                anyhow::bail!("FTP 登录认证失败 ({c_pass}): {m_pass}");
            }
        } else if c_user != 230 {
            anyhow::bail!("FTP USER 命令失败 ({c_user}): {m_user}");
        }

        // Request UTF-8 support for Chinese/Unicode filenames (ignore if unsupported)
        let _ = send_cmd_raw(&mut wr, &mut reader, "OPTS UTF8 ON");
        // Switch to binary mode (`TYPE I`) so photos/videos/ZIPs are never corrupted
        let (c_type, m_type) = send_cmd_raw(&mut wr, &mut reader, "TYPE I")?;
        if c_type != 200 {
            anyhow::bail!("FTP 切换二进制模式失败 ({c_type}): {m_type}");
        }

        Ok((reader, writer, peer_ip))
    }

    fn reconnect(&mut self) -> Result<()> {
        let (r, w, ip) = Self::open_control(&self.host, self.port, &self.user, &self.pass)?;
        self.reader = r;
        self.writer = w;
        self.peer_ip = ip;
        self.created_dirs.clear();
        Ok(())
    }

    fn cmd(&mut self, line: &str) -> Result<(u16, String)> {
        match send_cmd_raw(&mut self.writer, &mut self.reader, line) {
            Ok(res) => Ok(res),
            Err(_) => {
                // Auto-reconnect once if FTP server dropped idle control connection
                self.reconnect()?;
                send_cmd_raw(&mut self.writer, &mut self.reader, line)
            }
        }
    }

    fn abs_path(&self, rel: &str) -> String {
        let clean = normalize_rel(rel);
        let base = self.base_dir.trim_end_matches('/');
        if clean.is_empty() {
            if base.is_empty() {
                "/".to_string()
            } else {
                base.to_string()
            }
        } else if base.is_empty() {
            format!("/{clean}")
        } else {
            format!("{base}/{clean}")
        }
    }

    fn ensure_abs_dir(&mut self, abs_dir: &str) -> Result<()> {
        let clean = abs_dir.trim_end_matches('/');
        if clean.is_empty() || clean == "/" || self.created_dirs.contains(clean) {
            return Ok(());
        }
        let mut cur = String::new();
        for seg in clean.split('/').filter(|s| !s.is_empty()) {
            cur.push('/');
            cur.push_str(seg);
            if self.created_dirs.contains(&cur) {
                continue;
            }
            let (code, _) = self.cmd(&format!("MKD {cur}"))?;
            // 257 = created, 550/521 = already exists (verify via CWD if unsure)
            if code != 257 {
                let (cwd_code, cwd_msg) = self.cmd(&format!("CWD {cur}"))?;
                if cwd_code != 250 {
                    anyhow::bail!("FTP 无法创建或进入目录 {cur} ({cwd_code}): {cwd_msg}");
                }
            }
            self.created_dirs.insert(cur.clone());
        }
        Ok(())
    }

    fn open_data_stream(&mut self) -> Result<TcpStream> {
        let (code, msg) = self.cmd("PASV")?;
        if code == 227 {
            if let Some((ip, port)) = parse_pasv_addr(&msg) {
                // NAT protection: if server replies 0.0.0.0 or private/loopback mismatch, use control peer IP
                let target_ip = if ip.is_unspecified()
                    || (ip.is_loopback() && !self.peer_ip.is_loopback())
                {
                    self.peer_ip
                } else {
                    IpAddr::V4(ip)
                };
                let sock = SocketAddr::new(target_ip, port);
                let data = TcpStream::connect_timeout(&sock, Duration::from_secs(20))
                    .with_context(|| format!("FTP PASV 数据通道连接 {sock} 失败"))?;
                data.set_read_timeout(Some(Duration::from_secs(60)))?;
                data.set_write_timeout(Some(Duration::from_secs(60)))?;
                return Ok(data);
            }
        }

        // Fallback to EPSV (RFC 2428)
        let (ec, em) = self.cmd("EPSV")?;
        if ec == 229 {
            if let Some(port) = parse_epsv_port(&em) {
                let sock = SocketAddr::new(self.peer_ip, port);
                let data = TcpStream::connect_timeout(&sock, Duration::from_secs(20))
                    .with_context(|| format!("FTP EPSV 数据通道连接 {sock} 失败"))?;
                data.set_read_timeout(Some(Duration::from_secs(60)))?;
                data.set_write_timeout(Some(Duration::from_secs(60)))?;
                return Ok(data);
            }
        }
        anyhow::bail!("FTP 进入被动模式(PASV/EPSV)失败: ({code}) {msg}")
    }
}

impl Drop for FtpBackend {
    fn drop(&mut self) {
        let _ = self.writer.write_all(b"QUIT\r\n");
    }
}

impl BackupBackend for FtpBackend {
    fn test_connection(&mut self) -> Result<String> {
        let base = self.base_dir.clone();
        self.ensure_abs_dir(&base)?;
        let probe = format!(".lumina_probe_{}", &uuid::Uuid::new_v4().to_string()[..8]);
        self.upload_bytes(&probe, b"lumina_ok")?;
        let got = self.download_bytes(&probe)?;
        let _ = self.delete_file(&probe);
        if got != b"lumina_ok" {
            anyhow::bail!("FTP 读写校验内容不一致");
        }
        Ok(format!(
            "FTP 连接及读写校验成功：{}:{} ({})",
            self.host, self.port, self.base_dir
        ))
    }

    fn ensure_dir(&mut self, rel_dir: &str) -> Result<()> {
        let abs = self.abs_path(rel_dir);
        self.ensure_abs_dir(&abs)
    }

    fn exists(&mut self, rel_path: &str) -> Result<bool> {
        let abs = self.abs_path(rel_path);
        let (code, _) = self.cmd(&format!("SIZE {abs}"))?;
        Ok(code == 213)
    }

    fn upload_bytes(&mut self, rel_path: &str, data: &[u8]) -> Result<()> {
        let abs = self.abs_path(rel_path);
        if let Some((parent, _)) = abs.rsplit_once('/') {
            if !parent.is_empty() {
                self.ensure_abs_dir(parent)?;
            }
        }
        let mut data_sock = self.open_data_stream()?;
        let (code, msg) = self.cmd(&format!("STOR {abs}"))?;
        if code != 150 && code != 125 {
            anyhow::bail!("FTP STOR {abs} 被拒绝 ({code}): {msg}");
        }
        data_sock.write_all(data)?;
        data_sock.flush()?;
        let _ = data_sock.shutdown(Shutdown::Write);
        drop(data_sock);

        let (done_code, done_msg) = read_reply(&mut self.reader)?;
        if done_code != 226 && done_code != 250 {
            anyhow::bail!("FTP 上传确认失败 ({done_code}): {done_msg}");
        }
        Ok(())
    }

    fn download_bytes(&mut self, rel_path: &str) -> Result<Vec<u8>> {
        let abs = self.abs_path(rel_path);
        let mut data_sock = self.open_data_stream()?;
        let (code, msg) = self.cmd(&format!("RETR {abs}"))?;
        if code != 150 && code != 125 {
            anyhow::bail!("FTP RETR {abs} 失败 ({code}): {msg}");
        }
        let mut out = Vec::new();
        data_sock.read_to_end(&mut out)?;
        drop(data_sock);

        let (done_code, done_msg) = read_reply(&mut self.reader)?;
        if done_code != 226 && done_code != 250 {
            anyhow::bail!("FTP 下载确认失败 ({done_code}): {done_msg}");
        }
        Ok(out)
    }

    fn upload_file(
        &mut self,
        rel_path: &str,
        local_path: &Path,
        cancel: &AtomicBool,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<u64> {
        let abs = self.abs_path(rel_path);
        if let Some((parent, _)) = abs.rsplit_once('/') {
            if !parent.is_empty() {
                self.ensure_abs_dir(parent)?;
            }
        }
        let mut src = File::open(local_path)
            .with_context(|| format!("无法打开源文件 {}", local_path.display()))?;
        let mut data_sock = self.open_data_stream()?;
        let (code, msg) = self.cmd(&format!("STOR {abs}"))?;
        if code != 150 && code != 125 {
            anyhow::bail!("FTP STOR {abs} 被拒绝 ({code}): {msg}");
        }

        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(data_sock);
                let _ = self.reconnect();
                let _ = self.delete_file(rel_path);
                anyhow::bail!("备份任务已取消");
            }
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            data_sock.write_all(&buf[..n])?;
            total += n as u64;
            on_bytes(n as u64);
        }
        data_sock.flush()?;
        let _ = data_sock.shutdown(Shutdown::Write);
        drop(data_sock);

        let (done_code, done_msg) = read_reply(&mut self.reader)?;
        if done_code != 226 && done_code != 250 {
            anyhow::bail!("FTP 文件上传确认失败 ({done_code}): {done_msg}");
        }
        Ok(total)
    }

    fn download_file(
        &mut self,
        rel_path: &str,
        local_dest: &Path,
        cancel: &AtomicBool,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<u64> {
        if let Some(parent) = local_dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let abs = self.abs_path(rel_path);
        let mut data_sock = self.open_data_stream()?;
        let (code, msg) = self.cmd(&format!("RETR {abs}"))?;
        if code != 150 && code != 125 {
            anyhow::bail!("FTP RETR {abs} 失败 ({code}): {msg}");
        }
        let mut dst = File::create(local_dest)?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(data_sock);
                drop(dst);
                let _ = std::fs::remove_file(local_dest);
                let _ = self.reconnect();
                anyhow::bail!("恢复任务已取消");
            }
            let n = data_sock.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
            total += n as u64;
            on_bytes(n as u64);
        }
        dst.flush()?;
        drop(data_sock);

        let (done_code, done_msg) = read_reply(&mut self.reader)?;
        if done_code != 226 && done_code != 250 {
            anyhow::bail!("FTP 文件下载确认失败 ({done_code}): {done_msg}");
        }
        Ok(total)
    }

    fn list_dir(&mut self, rel_dir: &str) -> Result<Vec<String>> {
        let abs = self.abs_path(rel_dir);
        let mut data_sock = self.open_data_stream()?;
        let (code, _) = self.cmd(&format!("NLST {abs}"))?;
        if code != 150 && code != 125 {
            drop(data_sock);
            return Ok(Vec::new());
        }
        let mut raw = Vec::new();
        data_sock.read_to_end(&mut raw)?;
        drop(data_sock);
        let _ = read_reply(&mut self.reader);

        let txt = String::from_utf8_lossy(&raw);
        let mut entries = Vec::new();
        for line in txt.lines() {
            let trimmed = line.trim().trim_end_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
            if !base.is_empty() && base != "." && base != ".." && !base.starts_with('.') {
                if !entries.iter().any(|e| e == base) {
                    entries.push(base.to_string());
                }
            }
        }
        entries.sort();
        Ok(entries)
    }

    fn delete_file(&mut self, rel_path: &str) -> Result<()> {
        let abs = self.abs_path(rel_path);
        let (code, msg) = self.cmd(&format!("DELE {abs}"))?;
        if code != 250 && code != 550 {
            anyhow::bail!("FTP DELE {abs} 失败 ({code}): {msg}");
        }
        Ok(())
    }

    fn delete_dir_all(&mut self, rel_dir: &str) -> Result<()> {
        let children = self.list_dir(rel_dir).unwrap_or_default();
        let base_rel = normalize_rel(rel_dir);
        for child in children {
            let child_rel = if base_rel.is_empty() {
                child
            } else {
                format!("{base_rel}/{child}")
            };
            let abs_child = self.abs_path(&child_rel);
            let (code, _) = self.cmd(&format!("DELE {abs_child}"))?;
            if code != 250 {
                // Likely a subdirectory: recurse
                let _ = self.delete_dir_all(&child_rel);
            }
        }
        let abs = self.abs_path(rel_dir);
        let _ = self.cmd(&format!("RMD {abs}"));
        self.created_dirs.remove(abs.trim_end_matches('/'));
        Ok(())
    }
}

fn send_cmd_raw(
    writer: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    line: &str,
) -> Result<(u16, String)> {
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\r\n")?;
    writer.flush()?;
    read_reply(reader)
}

fn read_reply(reader: &mut BufReader<TcpStream>) -> Result<(u16, String)> {
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        anyhow::bail!("FTP 连接已意外断开");
    }
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    if trimmed.len() < 3 {
        anyhow::bail!("无效的 FTP 响应: {trimmed}");
    }
    let code: u16 = trimmed[..3]
        .parse()
        .with_context(|| format!("解析 FTP 响应码失败: {trimmed}"))?;
    let mut full = trimmed.to_string();

    // RFC 959 multi-line reply: "XYZ-..." continues until a line starting with "XYZ "
    if trimmed.as_bytes().get(3) == Some(&b'-') {
        let prefix = format!("{:03} ", code);
        loop {
            let mut next = String::new();
            let k = reader.read_line(&mut next)?;
            if k == 0 {
                break;
            }
            let t = next.trim_end_matches(&['\r', '\n'][..]);
            full.push('\n');
            full.push_str(t);
            if t.starts_with(&prefix) {
                break;
            }
        }
    }
    Ok((code, full))
}

fn parse_pasv_addr(reply: &str) -> Option<(Ipv4Addr, u16)> {
    let start = reply.find('(')?;
    let end = reply[start + 1..].find(')')? + start + 1;
    let nums: Vec<u16> = reply[start + 1..end]
        .split(',')
        .filter_map(|s| s.trim().parse::<u16>().ok())
        .collect();
    if nums.len() < 6 {
        return None;
    }
    let ip = Ipv4Addr::new(
        nums[0] as u8,
        nums[1] as u8,
        nums[2] as u8,
        nums[3] as u8,
    );
    let port = nums[4] * 256 + nums[5];
    Some((ip, port))
}

fn parse_epsv_port(reply: &str) -> Option<u16> {
    let start = reply.find("(|")?;
    let end = reply[start + 1..].find(')')? + start + 1;
    let inner = &reply[start + 1..end];
    let parts: Vec<&str> = inner.split('|').collect();
    parts.get(3)?.trim().parse::<u16>().ok()
}
