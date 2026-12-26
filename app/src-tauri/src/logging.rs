//! 滚动日志文件输出与内存诊断环形缓冲（支持桌面/手机一键复制与局域网实时拉取日志）。

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_RING_LINES: usize = 1500;
// 写入与轮换期间不读取半行或跨两次轮换的文件。记录本次运行是否有写入失败。
static FILE_ERROR: Mutex<bool> = Mutex::new(false);

fn ring_buffer() -> &'static Mutex<VecDeque<String>> {
    static RING: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
    RING.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_RING_LINES)))
}

fn push_ring_line(line: String) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(mut guard) = ring_buffer().lock() {
        if guard.len() >= MAX_RING_LINES {
            guard.pop_front();
        }
        guard.push_back(trimmed.to_string());
    }
}

/// 写入来自前端或原生桥接层的诊断事件（同步进入文件日志与内存诊断缓冲）。
pub fn record_diagnostic(category: &str, message: &str) {
    let clean_cat = category.trim();
    let clean_msg = message.trim();
    if clean_msg.is_empty() {
        return;
    }
    log::info!("[DIAG:{clean_cat}] {clean_msg}");
}

/// 读取最近 `limit` 条按时间顺序排列的运行与诊断日志。
pub fn recent_logs(limit: usize) -> Vec<String> {
    let cap = limit.clamp(1, MAX_RING_LINES);
    let Ok(guard) = ring_buffer().lock() else {
        return Vec::new();
    };
    let skip = guard.len().saturating_sub(cap);
    guard.iter().skip(skip).cloned().collect()
}

fn retained_files(path: &Path) -> io::Result<(String, bool)> {
    let previous = path.with_extension("old.log");
    let mut text = match fs::read_to_string(previous) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let has_previous = !text.is_empty();
    if has_previous && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&fs::read_to_string(path)?);
    Ok((text, has_previous))
}

/// 导出仍保存在本机的两份日志，磁盘异常时明确标记内存记录的范围。
pub fn diagnostic_logs(path: &Path) -> (Vec<String>, &'static str) {
    let files = FILE_ERROR.lock().ok().and_then(|failed| {
        if *failed { None } else { retained_files(path).ok() }
    });
    if let Some((text, previous)) = files {
        let source = if previous { "previous_and_current" } else { "current" };
        return (text.lines().map(super::redact_sensitive_query).collect(), source);
    }
    let memory = recent_logs(MAX_RING_LINES).iter()
        .map(|line| super::redact_sensitive_query(line)).collect();
    (memory, "memory_only")
}

pub fn init_rotating_logger(log_path: PathBuf) {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    builder.format(|buf, record| {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let secs_day = (ms / 1000) % 86_400;
        let h = secs_day / 3600;
        let m = (secs_day % 3600) / 60;
        let s = secs_day % 60;
        let millis = ms % 1000;
        writeln!(
            buf,
            "[{:02}:{:02}:{:02}.{:03} {} {}] {}",
            h,
            m,
            s,
            millis,
            record.level(),
            record.target(),
            record.args()
        )
    });
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file_writer = RotatingFileWriter::open(log_path).ok();
    builder.target(env_logger::Target::Pipe(Box::new(TeeLogWriter {
        file: file_writer,
        line_buf: String::new(),
    })));
    let _ = builder.try_init();
}

struct TeeLogWriter {
    file: Option<RotatingFileWriter>,
    line_buf: String,
}

impl Write for TeeLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut failed) = FILE_ERROR.lock() {
            if self.file.as_mut().is_none_or(|fw| fw.write_all(buf).is_err()) {
                *failed = true;
            }
        }
        let text = String::from_utf8_lossy(buf);
        for ch in text.chars() {
            if ch == '\n' {
                let done = std::mem::take(&mut self.line_buf);
                push_ring_line(done);
            } else if ch != '\r' {
                self.line_buf.push(ch);
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(fw) = self.file.as_mut() {
            let _ = fw.flush();
        }
        if !self.line_buf.is_empty() {
            let done = std::mem::take(&mut self.line_buf);
            push_ring_line(done);
        }
        Ok(())
    }
}

struct RotatingFileWriter {
    path: PathBuf,
    file: File,
    written: u64,
}

impl RotatingFileWriter {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;

    fn open(path: PathBuf) -> io::Result<Self> {
        let existing_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if existing_len >= Self::MAX_BYTES {
            Self::rotate_and_create(path)
        } else {
            let file = OpenOptions::new().create(true).append(true).open(&path)?;
            Ok(Self {
                path,
                file,
                written: existing_len,
            })
        }
    }

    fn rotate_and_create(path: PathBuf) -> io::Result<Self> {
        if path.exists() {
            let old = path.with_extension("old.log");
            if old.try_exists()? {
                fs::remove_file(&old)?;
            }
            fs::rename(&path, old)?;
        }
        let file = File::create(&path)?;
        Ok(Self {
            path,
            file,
            written: 0,
        })
    }
}

impl Write for RotatingFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written >= Self::MAX_BYTES {
            *self = Self::rotate_and_create(self.path.clone())?;
        }
        let n = self.file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_both_generations_in_order_without_pairing_secrets() {
        let path = std::env::temp_dir().join(format!("{}.log", uuid::Uuid::new_v4()));
        let mut log = RotatingFileWriter::open(path.clone()).unwrap();
        for i in 0..1550 {
            writeln!(log, "{i}").unwrap();
        }
        log.written = RotatingFileWriter::MAX_BYTES;
        writeln!(log, "token=abc123&code=xyz&accesskey=example").unwrap();
        let (lines, source) = diagnostic_logs(&path);
        assert_eq!(source, "previous_and_current");
        assert_eq!(lines.len(), 1551);
        assert_eq!(lines[0], "0");
        assert_eq!(lines[1549], "1549");
        assert_eq!(lines[1550], "token=***&code=***&accesskey=***");
        drop(log);
        fs::remove_file(path.with_extension("old.log")).unwrap();
        fs::remove_file(path).unwrap();
    }
}
