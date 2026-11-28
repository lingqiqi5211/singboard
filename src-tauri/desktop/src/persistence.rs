//! Queue snapshots in UI event order and flush the last rename on exit.
use std::{fs, io, path::{Path, PathBuf}, sync::{OnceLock, mpsc}};
use futures::channel::oneshot;
use serde::Serialize;

enum Request {
    Save(PathBuf, Vec<u8>),
    Flush(oneshot::Sender<()>),
}

static WRITER: OnceLock<mpsc::Sender<Request>> = OnceLock::new();

fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() { fs::create_dir_all(dir)?; }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, data)?;
    fs::rename(tmp, path)
}

pub fn save(path: PathBuf, value: &impl Serialize) {
    let writer = WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for request in rx {
                match request {
                    Request::Save(path, data) => {
                        if let Err(e) = replace(&path, &data) {
                            eprintln!("保存 {} 失败：{e}", path.display());
                        }
                    }
                    Request::Flush(done) => { let _ = done.send(()); }
                }
            }
        });
        tx
    });
    match serde_json::to_vec_pretty(value) {
        Ok(data) => { let _ = writer.send(Request::Save(path, data)); }
        Err(e) => eprintln!("序列化 {} 失败：{e}", path.display()),
    }
}

pub async fn flush() {
    if let Some(writer) = WRITER.get() {
        let (done, pending) = oneshot::channel();
        if writer.send(Request::Flush(done)).is_ok() { let _ = pending.await; }
    }
}
