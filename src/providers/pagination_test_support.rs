use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use serde_json::Value;
use url::Url;
use uuid::Uuid;

use super::SyncCheckpoints;
use crate::{
    Create, Data, Delete, Page, Receipt, Record, Result, SourceRef, Storage, StorageError, Update,
    Upsert, Upserted,
};

pub struct Server {
    pub url: String,
    addr: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    pub fn start(mut respond: impl FnMut(&Url) -> (u16, Value) + Send + 'static) -> Self {
        Self::start_with_headers(move |url| {
            let (status, body) = respond(url);
            (status, Vec::new(), body)
        })
    }

    pub fn start_with_headers(
        mut respond: impl FnMut(&Url) -> (u16, Vec<(&'static str, String)>, Value) + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for socket in listener.incoming() {
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                let mut stream = socket.unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let url = Url::parse(&format!(
                    "http://{addr}{}",
                    line.split_whitespace().nth(1).unwrap()
                ))
                .unwrap();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let (status, headers, value) = respond(&url);
                let body = value.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status} fixture\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                )
                .unwrap();
                for (name, value) in headers {
                    write!(stream, "{name}: {value}\r\n").unwrap();
                }
                write!(stream, "\r\n{body}").unwrap();
            }
        });
        Self {
            url: format!("http://{addr}"),
            addr,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        let result = self.thread.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

pub fn query(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

#[derive(Default)]
pub struct Store {
    pub state: Mutex<Option<Value>>,
    pub rows: Mutex<BTreeMap<String, Data>>,
    pub fail_once: Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl SyncCheckpoints for Store {
    async fn load(&self) -> Result<Option<Value>> {
        Ok(self.state.lock().unwrap().clone())
    }
    async fn save(&self, expected: Option<&Value>, next: Option<&Value>) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        if state.as_ref() != expected {
            return Err(StorageError::StaleSync);
        }
        *state = next.cloned();
        Ok(())
    }
}

#[async_trait::async_trait]
impl Storage for Store {
    async fn begin_sync(&self) -> Result<i64> {
        Ok(1)
    }
    async fn upsert(&self, resource: &str, input: Upsert) -> Result<Upserted> {
        let mut fail = self.fail_once.lock().unwrap();
        if fail.as_ref() == Some(&input.provider_key) {
            *fail = None;
            return Err(StorageError::Backend);
        }
        let mut rows = self.rows.lock().unwrap();
        let changed = rows.get(&input.provider_key) != Some(&input.data);
        rows.insert(input.provider_key, input.data);
        Ok(Upserted {
            changed,
            receipt: Receipt {
                source: SourceRef {
                    instance_id: Uuid::nil(),
                    resource: resource.into(),
                    record_id: Uuid::nil(),
                },
                revision: 1,
            },
        })
    }
    async fn create(&self, _: &str, _: Create) -> Result<Receipt> {
        unreachable!()
    }
    async fn get(&self, _: &str, _: Uuid) -> Result<Option<Record>> {
        unreachable!()
    }
    async fn list(&self, _: &str, _: Option<&str>, _: u32) -> Result<Page> {
        unreachable!()
    }
    async fn update(&self, _: &str, _: Uuid, _: Update) -> Result<Receipt> {
        unreachable!()
    }
    async fn delete(&self, _: &str, _: Uuid, _: Delete) -> Result<Receipt> {
        unreachable!()
    }
}
