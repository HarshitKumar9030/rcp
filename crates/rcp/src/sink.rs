//! Optional checkpoint sinks. Only a mock Pier sink exists in this milestone: it
//! writes deliveries to a local directory so tests can observe exactly what would
//! have left the machine. It does NOT prove live Pier delivery.

use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct MockPier {
    pub dir: PathBuf,
}

pub enum Delivery {
    /// Newly accepted by the sink; the string is the sink's receipt.
    Accepted(String),
    /// The sink already had this checkpoint ID (retry after a lost ack).
    AlreadyHad(String),
}

impl MockPier {
    pub fn new(dir: PathBuf) -> std::io::Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(MockPier { dir })
    }

    /// Deliver one checkpoint, keyed by its local checkpoint ID so retries are idempotent.
    pub fn deliver(&self, checkpoint_id: &str, payload: &Value) -> std::io::Result<Delivery> {
        let mut log = OpenOptions::new().create(true).append(true).open(self.dir.join("attempts.log"))?;
        writeln!(log, "{checkpoint_id}")?;
        let path = self.dir.join(format!("{checkpoint_id}.json"));
        let receipt = format!("mock-pier:{checkpoint_id}");
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                f.write_all(serde_json::to_string_pretty(payload)?.as_bytes())?;
                f.sync_all()?;
                Ok(Delivery::Accepted(receipt))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(Delivery::AlreadyHad(receipt)),
            Err(e) => Err(e),
        }
    }
}
