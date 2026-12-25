//! A registry only this computer can reach, holding only checked files. An
//! engine pointed at it cannot install anything Nodget has not approved.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};

use super::lock::Entry;
use crate::{error::Result, tool::files};

pub struct Loopback {
    address: SocketAddr,
    closing: Arc<AtomicBool>,
}

struct Shelf {
    files: BTreeMap<String, PathBuf>,
    packuments: BTreeMap<String, Vec<u8>>,
}

pub fn file_path(digest: &str) -> String {
    format!("/f/{}.tgz", digest.rsplit(':').next().unwrap_or(digest))
}

impl Loopback {
    pub fn serve(packages: &[(Entry, PathBuf)]) -> Result<Self> {
        let (listener, address) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| {
                let address = listener.local_addr()?;
                Ok((listener, address))
            })
            .map_err(crate::tool::home::io("127.0.0.1".as_ref(), "listening on"))?;
        let shelf = Arc::new(Shelf {
            files: packages
                .iter()
                .map(|(entry, path)| (file_path(&entry.digest), path.clone()))
                .collect(),
            packuments: packuments(packages, address),
        });
        let closing = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&closing);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let shelf = Arc::clone(&shelf);
                thread::spawn(move || {
                    let _ = answer(stream, &shelf);
                });
            }
        });
        Ok(Self { address, closing })
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Relaxed);
        // wakes the listener so it can see that it is over
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(200));
    }
}

fn packuments(packages: &[(Entry, PathBuf)], address: SocketAddr) -> BTreeMap<String, Vec<u8>> {
    let mut found: BTreeMap<String, Value> = BTreeMap::new();
    for (entry, _) in packages {
        let body = found.entry(entry.name.clone()).or_insert_with(
            || json!({"name": entry.name, "dist-tags": {"latest": entry.version}, "versions": {}}),
        );
        let mut version = entry.manifest();
        version["dist"] = json!({
            "tarball": format!("http://{address}{}", file_path(&entry.digest)),
            "integrity": files::sri_from_digest(&entry.digest),
        });
        body["versions"][&entry.version] = version;
    }
    found
        .into_iter()
        .map(|(name, body)| (format!("/{name}"), body.to_string().into_bytes()))
        .collect()
}

fn answer(stream: TcpStream, shelf: &Shelf) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
                break;
            }
        }
        let path = path.replace("%2f", "/").replace("%2F", "/");
        let mut head = |status: &str, length: u64| {
            write!(
                writer,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {length}\r\n\r\n"
            )
        };
        if let Some(file) = shelf.files.get(&path) {
            let mut file = File::open(file)?;
            head("200 OK", file.metadata()?.len())?;
            io::copy(&mut file, &mut writer)?;
        } else if let Some(body) = shelf.packuments.get(&path) {
            head("200 OK", body.len() as u64)?;
            writer.write_all(body)?;
        } else {
            head("404 Not Found", 0)?;
        }
    }
}
