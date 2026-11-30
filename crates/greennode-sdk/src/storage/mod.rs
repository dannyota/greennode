//! vStorage product API management operations.

mod auto_renew;
mod auto_renew_models;
mod auto_renew_write;
mod buckets;
mod catalog;
mod catalog_models;
mod key_delivery;
mod key_write_models;
mod key_writes;
mod models;
mod object;
mod prices;
mod project_write_models;
mod project_writes;
mod reads;
mod wire;
mod write_wire;

pub use auto_renew_models::*;
pub use buckets::*;
pub use catalog_models::*;
pub use key_delivery::AttachAfterCreateFailed;
pub use key_write_models::*;
pub use key_writes::issued_s3_key_secret;
pub use models::{Project, Region, S3Key};
pub use object::{ObjectClient, ObjectConfig, ObjectCredentials};
pub use prices::*;
pub use project_write_models::{
    CreateProjectOutput, DeleteProjectInput, DeleteProjectOutput, PaymentRequired, ProjectNotEmpty,
};
pub use reads::*;
pub(crate) use reads::{ValidatedRegionRows, decode_catalogue_regions};

use std::sync::{Arc, Mutex};

use crate::Config;
use crate::config::session::Session;

/// Manages regional vStorage projects through the product API.
#[derive(Clone)]
pub struct Client {
    session: Arc<Session>,
    configured_region: String,
    regions: Arc<Mutex<Option<Arc<reads::RegionCatalog>>>>,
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
