//! No cameras: see `camera.rs`.
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use async_channel::Receiver;
use negs_app::imports::Signature;

use super::Connected;

pub struct Catalog(Infallible);

pub fn start() -> Option<Receiver<()>> {
    None
}

pub fn connected() -> Vec<Connected> {
    vec![]
}

pub fn open(_: usize) -> Receiver<Result<Arc<Catalog>, String>> {
    async_channel::bounded(1).1
}

impl Catalog {
    pub fn photos(&self) -> BTreeSet<PathBuf> {
        match self.0 {}
    }

    pub fn is_gone(&self) -> bool {
        match self.0 {}
    }

    pub fn taken(&self, _: &Path) -> Option<negs_library::Taken> {
        match self.0 {}
    }

    pub fn thumbnail(&self, _: &Path, _: u32) -> Receiver<Vec<u8>> {
        match self.0 {}
    }
}

impl negs_app::transfer::Camera for Catalog {
    fn signature(&self, _: &Path) -> Option<Signature> {
        match self.0 {}
    }

    fn fetch(&self, _: &Path, _: &Path, _: &AtomicBool) -> anyhow::Result<()> {
        match self.0 {}
    }
}
