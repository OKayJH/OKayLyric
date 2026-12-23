//! 滚动日志文件输出（单文件 2MB 自动轮转，保留上一份历史日志）。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;

pub fn init_rotating_logger(log_path: PathBuf) {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(writer) = RotatingFileWriter::open(log_path) {
        builder.target(env_logger::Target::Pipe(Box::new(writer)));
    }
    let _ = builder.try_init();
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
            let _ = fs::remove_file(&old);
            let _ = fs::rename(&path, old);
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
            if let Ok(fresh) = Self::rotate_and_create(self.path.clone()) {
                *self = fresh;
            }
        }
        let n = self.file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
