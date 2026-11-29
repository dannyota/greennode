//! vStorage product API management operations.

mod models;
mod reads;
mod wire;

pub use models::{Project, Region, S3Key};
pub use reads::*;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::Config;
use crate::config::session::Session;
use crate::quote::catalog::StorageRegion;

/// Manages regional vStorage projects through the product API.
#[derive(Clone)]
pub struct Client {
    session: Arc<Session>,
    configured_region: String,
    regions: Arc<Mutex<HashMap<String, StorageRegion>>>,
}

impl Client {
    /// Constructs a management client that shares the configuration's session.
    pub fn new(config: &Config) -> Self {
        Self {
            session: Arc::clone(config.session()),
            configured_region: config.region().to_owned(),
            regions: Arc::default(),
        }
    }
}
